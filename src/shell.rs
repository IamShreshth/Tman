use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

enum ReaderEvent {
    Updated,
    Closed,
    Failed(String),
}

pub struct ShellPane {
    parser: Arc<Mutex<vt100::Parser>>,
    reader_events: mpsc::Receiver<ReaderEvent>,
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    _reader_thread: JoinHandle<()>,
    size: PtySize,
    exited: Option<u32>,
    reader_closed: bool,
}

impl ShellPane {
    pub fn new(cwd: &Path, rows: u16, cols: u16) -> io::Result<Self> {
        let shell = std::env::var_os("SHELL")
            .filter(|shell| !shell.is_empty())
            .unwrap_or_else(|| "/bin/zsh".into());
        Self::with_shell(cwd, rows, cols, shell)
    }

    fn with_shell(cwd: &Path, rows: u16, cols: u16, shell: OsString) -> io::Result<Self> {
        let size = PtySize {
            rows: rows.max(1),
            cols: cols.max(1),
            pixel_width: 0,
            pixel_height: 0,
        };
        let pty_system = native_pty_system();
        let pair = pty_system.openpty(size).map_err(other_error)?;
        let mut command = CommandBuilder::new(shell);
        command.arg("-i");
        command.cwd(cwd);
        command.env("TERM", "xterm-256color");
        command.env("TERM_PROGRAM", "tman");
        command.env_remove("TERM_SESSION_ID");
        if std::env::var_os("COLORTERM").is_some() {
            command.env("COLORTERM", "truecolor");
        } else {
            command.env_remove("COLORTERM");
        }
        let child = pair.slave.spawn_command(command).map_err(other_error)?;
        let reader = pair.master.try_clone_reader().map_err(other_error)?;
        let writer = pair.master.take_writer().map_err(other_error)?;
        let parser = Arc::new(Mutex::new(vt100::Parser::new(size.rows, size.cols, 10_000)));
        let (sender, reader_events) = mpsc::channel();
        let reader_parser = Arc::clone(&parser);
        let reader_thread = thread::spawn(move || {
            read_pty(reader, reader_parser, sender);
        });

        Ok(Self {
            parser,
            reader_events,
            master: pair.master,
            writer,
            child,
            _reader_thread: reader_thread,
            size,
            exited: None,
            reader_closed: false,
        })
    }

    pub fn with_screen<T>(&self, render: impl FnOnce(&vt100::Screen) -> T) -> T {
        let parser = self.parser.lock().expect("PTY parser mutex poisoned");
        render(parser.screen())
    }

    pub fn wait_for_output(&mut self, timeout: Duration) -> io::Result<bool> {
        let mut updated = false;
        let mut reader_error = None;
        match self.reader_events.recv_timeout(timeout) {
            Ok(ReaderEvent::Updated) => updated = true,
            Ok(ReaderEvent::Closed) => {
                self.reader_closed = true;
                updated = true;
            }
            Ok(ReaderEvent::Failed(error)) => reader_error = Some(error),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) if !self.reader_closed => {
                reader_error = Some("PTY reader thread disconnected".to_string());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }
        loop {
            match self.reader_events.try_recv() {
                Ok(ReaderEvent::Updated) => updated = true,
                Ok(ReaderEvent::Closed) => {
                    self.reader_closed = true;
                    updated = true;
                }
                Ok(ReaderEvent::Failed(error)) => {
                    reader_error = Some(error);
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if !self.reader_closed {
                        reader_error = Some("PTY reader thread disconnected".to_string());
                    }
                    break;
                }
            }
        }
        if self.exited.is_none() {
            if let Some(status) = self.child.try_wait()? {
                self.exited = Some(status.exit_code());
                updated = true;
            }
        }
        if self.exited.is_none() {
            if let Some(error) = reader_error {
                return Err(io::Error::new(io::ErrorKind::Other, error));
            }
        }
        Ok(updated)
    }

    pub fn resize(&mut self, rows: u16, cols: u16) -> io::Result<()> {
        let size = PtySize {
            rows: rows.max(1),
            cols: cols.max(1),
            pixel_width: 0,
            pixel_height: 0,
        };
        if size == self.size {
            return Ok(());
        }
        self.master.resize(size).map_err(other_error)?;
        let mut parser = self.parser.lock().expect("PTY parser mutex poisoned");
        parser.screen_mut().set_size(size.rows, size.cols);
        self.size = size;
        Ok(())
    }

    pub fn write_input(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.writer.write_all(bytes)?;
        self.writer.flush()
    }

    pub fn application_cursor(&self) -> bool {
        self.with_screen(vt100::Screen::application_cursor)
    }

    pub fn bracketed_paste(&self) -> bool {
        self.with_screen(vt100::Screen::bracketed_paste)
    }

    pub fn is_exited(&self) -> bool {
        self.exited.is_some()
    }

    pub fn exit_code(&self) -> Option<u32> {
        self.exited
    }
}

impl Drop for ShellPane {
    fn drop(&mut self) {
        if self.exited.is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn read_pty(
    mut reader: Box<dyn Read + Send>,
    parser: Arc<Mutex<vt100::Parser>>,
    sender: mpsc::Sender<ReaderEvent>,
) {
    let mut buffer = [0; 4096];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => {
                let _ = sender.send(ReaderEvent::Closed);
                return;
            }
            Ok(count) => {
                match parser.lock() {
                    Ok(mut parser) => parser.process(&buffer[..count]),
                    Err(error) => {
                        let _ = sender.send(ReaderEvent::Failed(error.to_string()));
                        return;
                    }
                }
                if sender.send(ReaderEvent::Updated).is_err() {
                    return;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                let _ = sender.send(ReaderEvent::Failed(error.to_string()));
                return;
            }
        }
    }
}

fn other_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::Other, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn pty_parser_receives_interactive_shell_output_and_exit() {
        let mut shell = ShellPane::with_shell(Path::new("/"), 24, 80, "/bin/sh".into()).unwrap();
        shell
            .write_input(b"printf 'TMAN_PTY_OK\\n'\rexit\r")
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !shell.is_exited() && Instant::now() < deadline {
            shell.wait_for_output(Duration::from_millis(25)).unwrap();
        }
        assert!(shell.is_exited(), "embedded shell did not exit");
        assert_eq!(shell.exit_code(), Some(0));
        assert!(shell.with_screen(|screen| screen.contents().contains("TMAN_PTY_OK")));
    }
}
