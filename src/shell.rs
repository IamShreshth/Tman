use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

enum ReaderEvent {
    Updated,
    Closed,
    Failed(String),
    Cwd(PathBuf),
    PromptReady,
    CommandStarted,
    CommandFinished(i32),
    CommandLine(String),
}

#[derive(Debug)]
pub enum ShellEvent {
    Cwd(PathBuf),
    CommandFinished(i32),
    /// The command line the user is about to run (reported by tman's shell hooks).
    CommandLine(String),
}

pub struct ShellPane {
    parser: Arc<Mutex<vt100::Parser>>,
    reader_events: mpsc::Receiver<ReaderEvent>,
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    _reader_thread: JoinHandle<()>,
    size: PtySize,
    name: String,
    cwd: PathBuf,
    exited: Option<u32>,
    reader_closed: bool,
    reader_closed_at: Option<Instant>,
    prompt_ready: bool,
    /// True once the shell has emitted any OSC 133 marker, i.e. tman's prompt hooks are loaded.
    hooks_seen: bool,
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
        let name = Path::new(&shell)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "shell".into());
        let mut command = CommandBuilder::new(shell);
        // Load tman's prompt hooks ourselves (after the user's own startup files), so cwd tracking,
        // prompt detection and History work even without `tman init` in the rc file, and always
        // match this binary's version.
        match (name.as_str(), integration_file(&name)) {
            ("bash", Some(rcfile)) => {
                command.arg("--rcfile");
                command.arg(rcfile);
                command.arg("-i");
            }
            ("fish", Some(init)) => {
                command.arg("-i");
                command.arg("-C");
                command.arg(format!("source {}", fish_quote(&init.to_string_lossy())));
            }
            _ => {
                command.arg("-i");
            }
        }
        command.cwd(cwd);
        command.env("TERM", "xterm-256color");
        command.env("TERM_PROGRAM", "tman");
        command.env("TMAN_SESSION", "1");
        command.env_remove("TERM_SESSION_ID");
        // A snapshot of the *outer* shell's history; the wrapper deletes it when tman exits.
        command.env_remove("TMAN_HISTORY_FILE");
        if supports_truecolor() {
            command.env("COLORTERM", "truecolor");
        } else {
            command.env_remove("COLORTERM");
        }
        let reader = pair.master.try_clone_reader().map_err(other_error)?;
        let writer = pair.master.take_writer().map_err(other_error)?;
        let child = pair.slave.spawn_command(command).map_err(other_error)?;
        let parser = Arc::new(Mutex::new(vt100::Parser::new(size.rows, size.cols, 10_000)));
        let (sender, reader_events) = mpsc::channel();
        let reader_parser = Arc::clone(&parser);
        let reader_thread = match thread::Builder::new()
            .name("tman-pty-reader".into())
            .spawn(move || read_pty(reader, reader_parser, sender))
        {
            Ok(thread) => thread,
            Err(error) => {
                let mut child = child;
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };

        Ok(Self {
            parser,
            reader_events,
            master: pair.master,
            writer,
            child,
            _reader_thread: reader_thread,
            size,
            name,
            cwd: cwd.to_path_buf(),
            exited: None,
            reader_closed: false,
            reader_closed_at: None,
            prompt_ready: false,
            hooks_seen: false,
        })
    }

    #[cfg(test)]
    pub fn with_shell_for_test() -> Self {
        Self::with_shell(Path::new("/"), 24, 80, "/bin/sh".into()).unwrap()
    }

    pub fn with_screen<T>(&self, render: impl FnOnce(&vt100::Screen) -> T) -> T {
        let parser = self.parser.lock().expect("PTY parser mutex poisoned");
        render(parser.screen())
    }

    pub fn wait_for_output(&mut self, timeout: Duration) -> io::Result<Vec<ShellEvent>> {
        let mut events = Vec::new();
        let mut reader_error = None;
        match self.reader_events.recv_timeout(timeout) {
            Ok(event) => reader_error = self.consume_reader_event(event, &mut events),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) if !self.reader_closed => {
                reader_error = Some("PTY reader thread disconnected".to_string());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }
        loop {
            match self.reader_events.try_recv() {
                Ok(event) => {
                    if let Some(error) = self.consume_reader_event(event, &mut events) {
                        reader_error = Some(error);
                        break;
                    }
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
            }
        }
        if self.exited.is_none()
            && self
                .reader_closed_at
                .is_some_and(|closed_at| closed_at.elapsed() >= Duration::from_secs(1))
        {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "PTY reader closed while the embedded shell was still running",
            ));
        }
        if self.exited.is_none() {
            if let Some(error) = reader_error {
                return Err(io::Error::new(io::ErrorKind::Other, error));
            }
        }
        Ok(events)
    }

    fn consume_reader_event(
        &mut self,
        event: ReaderEvent,
        events: &mut Vec<ShellEvent>,
    ) -> Option<String> {
        match event {
            ReaderEvent::Updated => {}
            ReaderEvent::Closed => {
                self.reader_closed = true;
                self.reader_closed_at.get_or_insert_with(Instant::now);
            }
            ReaderEvent::Failed(error) => return Some(error),
            ReaderEvent::Cwd(path) if path.is_dir() => {
                self.cwd = path.clone();
                events.push(ShellEvent::Cwd(path));
            }
            ReaderEvent::Cwd(_) => {}
            ReaderEvent::PromptReady => {
                self.hooks_seen = true;
                self.prompt_ready = true;
            }
            ReaderEvent::CommandStarted => {
                self.hooks_seen = true;
                self.prompt_ready = false;
            }
            ReaderEvent::CommandFinished(status) => {
                self.hooks_seen = true;
                events.push(ShellEvent::CommandFinished(status));
            }
            ReaderEvent::CommandLine(line) => events.push(ShellEvent::CommandLine(line)),
        }
        None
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

    pub fn mouse_protocol_mode(&self) -> vt100::MouseProtocolMode {
        self.with_screen(vt100::Screen::mouse_protocol_mode)
    }

    pub fn mouse_protocol_encoding(&self) -> vt100::MouseProtocolEncoding {
        self.with_screen(vt100::Screen::mouse_protocol_encoding)
    }

    pub fn bracketed_paste(&self) -> bool {
        self.with_screen(vt100::Screen::bracketed_paste)
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// The shell program's name (e.g. "bash"), for the tab bar.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn scrollback_by(&mut self, rows: isize) {
        let mut parser = self.parser.lock().expect("PTY parser mutex poisoned");
        let screen = parser.screen_mut();
        let current = screen.scrollback();
        let target = if rows < 0 {
            current.saturating_sub(rows.unsigned_abs())
        } else {
            current.saturating_add(rows as usize)
        };
        screen.set_scrollback(target);
    }

    pub fn copy_lines(&self, first: u16, last: u16) -> String {
        self.with_screen(|screen| {
            let (rows, cols) = screen.size();
            let start = first.min(last).min(rows.saturating_sub(1));
            let end = first.max(last).min(rows.saturating_sub(1));
            (start..=end)
                .map(|row| {
                    let mut line = String::new();
                    for col in 0..cols {
                        if let Some(cell) = screen.cell(row, col) {
                            if !cell.is_wide_continuation() {
                                line.push_str(cell.contents());
                            }
                        }
                    }
                    line.trim_end().to_string()
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
    }

    pub fn is_exited(&self) -> bool {
        self.exited.is_some()
    }

    /// Whether the shell is sitting at its prompt. Without tman's prompt hooks (e.g. the user's rc
    /// file does not eval `tman init`), there are no markers to go by, so fall back to "not running a
    /// full-screen program" instead of refusing input forever.
    pub fn prompt_ready(&self) -> bool {
        if self.hooks_seen {
            self.prompt_ready
        } else {
            !self.is_exited() && !self.with_screen(vt100::Screen::alternate_screen)
        }
    }

    pub fn exit_code(&self) -> Option<u32> {
        self.exited
    }
}

impl Drop for ShellPane {
    fn drop(&mut self) {
        if self.exited.is_none() {
            // SIGHUP lets the shell save its history and stop its jobs. A shell that ignores it
            // (e.g. `trap '' HUP`) must not hang tman on quit, so force-kill after a short grace period.
            let _ = self.child.kill();
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            if let Some(pid) = self.child.process_id() {
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
            }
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
    let mut osc = OscParser::default();
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => {
                let _ = sender.send(ReaderEvent::Closed);
                return;
            }
            Ok(count) => {
                for event in osc.feed(&buffer[..count]) {
                    if sender.send(event).is_err() {
                        return;
                    }
                }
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
            Err(error) if is_closed_pty_error(&error) => {
                let _ = sender.send(ReaderEvent::Closed);
                return;
            }
            Err(error) => {
                let _ = sender.send(ReaderEvent::Failed(error.to_string()));
                return;
            }
        }
    }
}

static INTEGRATION_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

/// A private (0700) directory holding the generated startup files for this tman process.
fn integration_dir() -> Option<&'static PathBuf> {
    INTEGRATION_DIR
        .get_or_init(|| {
            use std::os::unix::fs::DirBuilderExt;
            let base = std::env::temp_dir();
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            let dir = (0..8).find_map(|attempt| {
                let dir = base.join(format!("tman-{}-{nanos}-{attempt}", std::process::id()));
                std::fs::DirBuilder::new().mode(0o700).create(&dir).ok().map(|()| dir)
            })?;
            // Also clean up on any normal process exit (e.g. the test runner), not only via TermGuard.
            extern "C" fn cleanup_at_exit() {
                cleanup_integration();
            }
            unsafe {
                libc::atexit(cleanup_at_exit);
            }
            Some(dir)
        })
        .as_ref()
}

fn integration_file(shell: &str) -> Option<PathBuf> {
    let hooks = crate::init::session_hooks(shell)?;
    let (file, contents) = match shell {
        "bash" => (
            "bashrc",
            format!("# Generated by tman: your normal bash startup, then tman's session hooks.\nif [ -f ~/.bashrc ]; then . ~/.bashrc; fi\n{hooks}"),
        ),
        _ => ("init.fish", format!("# Generated by tman: session hooks.\n{hooks}")),
    };
    let path = integration_dir()?.join(file);
    if !path.exists() {
        std::fs::write(&path, contents).ok()?;
    }
    Some(path)
}

/// Removes the generated startup files; called when tman exits.
pub fn cleanup_integration() {
    if let Some(Some(dir)) = INTEGRATION_DIR.get() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn fish_quote(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

pub fn supports_truecolor() -> bool {
    std::env::var("COLORTERM")
        .map(|value| matches!(value.to_ascii_lowercase().as_str(), "truecolor" | "24bit"))
        .unwrap_or(false)
}

fn is_closed_pty_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
    ) || error.raw_os_error() == Some(libc::EIO)
}

const MAX_OSC_LENGTH: usize = 4096;

#[derive(Default)]
struct OscParser {
    state: OscState,
}

#[derive(Default)]
enum OscState {
    #[default]
    Ground,
    Escape,
    Collect(Vec<u8>),
    CollectEscape(Vec<u8>),
}

impl OscParser {
    fn feed(&mut self, bytes: &[u8]) -> Vec<ReaderEvent> {
        let mut events = Vec::new();
        for &byte in bytes {
            let state = std::mem::take(&mut self.state);
            self.state = match state {
                OscState::Ground if byte == 0x1b => OscState::Escape,
                OscState::Ground => OscState::Ground,
                OscState::Escape if byte == b']' => OscState::Collect(Vec::new()),
                OscState::Escape if byte == 0x1b => OscState::Escape,
                OscState::Escape => OscState::Ground,
                OscState::Collect(payload) if byte == 0x07 => {
                    if let Some(event) = parse_osc(&payload) {
                        events.push(event);
                    }
                    OscState::Ground
                }
                OscState::Collect(payload) if byte == 0x1b => {
                    OscState::CollectEscape(payload)
                }
                OscState::Collect(mut payload) => {
                    if append_osc_byte(&mut payload, byte) {
                        OscState::Collect(payload)
                    } else {
                        OscState::Ground
                    }
                }
                OscState::CollectEscape(payload) if byte == b'\\' => {
                    if let Some(event) = parse_osc(&payload) {
                        events.push(event);
                    }
                    OscState::Ground
                }
                OscState::CollectEscape(payload) if byte == 0x07 => {
                    if let Some(event) = parse_osc(&payload) {
                        events.push(event);
                    }
                    OscState::Ground
                }
                OscState::CollectEscape(payload) if byte == 0x1b => {
                    OscState::CollectEscape(payload)
                }
                OscState::CollectEscape(mut payload) => {
                    if append_osc_byte(&mut payload, 0x1b)
                        && append_osc_byte(&mut payload, byte)
                    {
                        OscState::Collect(payload)
                    } else {
                        OscState::Ground
                    }
                }
            };
        }
        events
    }
}

fn append_osc_byte(payload: &mut Vec<u8>, byte: u8) -> bool {
    if payload.len() == MAX_OSC_LENGTH {
        false
    } else {
        payload.push(byte);
        true
    }
}

fn parse_osc(payload: &[u8]) -> Option<ReaderEvent> {
    let payload = std::str::from_utf8(payload).ok()?;
    if let Some(uri) = payload.strip_prefix("7;") {
        return file_uri_path(uri).map(ReaderEvent::Cwd);
    }
    if let Some(line) = payload.strip_prefix("633;E;") {
        let line = line.trim();
        return (!line.is_empty()).then(|| ReaderEvent::CommandLine(line.to_string()));
    }
    let marker = payload.strip_prefix("133;")?;
    match marker {
        "A" => Some(ReaderEvent::PromptReady),
        "B" => Some(ReaderEvent::CommandStarted),
        _ => marker
            .strip_prefix("D;")
            .and_then(|status| status.split(';').next())
            .and_then(|status| status.parse().ok())
            .map(ReaderEvent::CommandFinished),
    }
}

fn file_uri_path(uri: &str) -> Option<PathBuf> {
    let remainder = uri.strip_prefix("file://")?;
    let path_start = remainder.find('/')?;
    let decoded = percent_decode(&remainder[path_start..])?;
    let path = PathBuf::from(decoded);
    path.is_absolute().then_some(path)
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = *bytes.get(index + 1)?;
            let low = *bytes.get(index + 2)?;
            decoded.push((hex_value(high)? << 4) | hex_value(low)?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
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
    fn recognizes_closed_pty_error_signals() {
        assert!(is_closed_pty_error(&io::Error::from(
            io::ErrorKind::BrokenPipe
        )));
        assert!(is_closed_pty_error(&io::Error::from_raw_os_error(libc::EIO)));
        assert!(!is_closed_pty_error(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
    }

    #[test]
    fn dropping_active_shell_reaps_child_without_waiting_on_the_reader() {
        let started = Instant::now();
        let shell = ShellPane::with_shell(Path::new("/"), 24, 80, "/bin/sh".into()).unwrap();
        drop(shell);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn dropping_a_shell_that_ignores_sighup_does_not_hang() {
        let mut shell = ShellPane::with_shell(Path::new("/"), 24, 80, "/bin/sh".into()).unwrap();
        shell.write_input(b"trap '' HUP; echo TRAPPED\r").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !shell.with_screen(|s| s.contents().contains("TRAPPED\n")) {
            shell.wait_for_output(Duration::from_millis(25)).unwrap();
        }
        let started = Instant::now();
        drop(shell);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn pty_parser_receives_interactive_shell_output_and_exit() {
        let mut shell = ShellPane::with_shell(Path::new("/"), 24, 80, "/bin/sh".into()).unwrap();
        shell
            .write_input(b"printf 'TMAN_PTY_OK\\n'\nprintf 'TMAN_SESSION=%s\\n' \"$TMAN_SESSION\"\rexit\r")
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !shell.is_exited() && Instant::now() < deadline {
            shell.wait_for_output(Duration::from_millis(25)).unwrap();
        }
        assert!(shell.is_exited(), "embedded shell did not exit");
        assert_eq!(shell.exit_code(), Some(0));
        assert!(shell.with_screen(|screen| screen.contents().contains("TMAN_PTY_OK")));
        assert!(shell.with_screen(|screen| screen.contents().contains("TMAN_SESSION=1")));
    }

    #[test]
    fn pty_delivers_osc_events_and_tracks_prompt_readiness() {
        let mut shell = ShellPane::with_shell(Path::new("/"), 24, 80, "/bin/sh".into()).unwrap();
        shell
            .write_input(
                b"printf '\\033]7;file://localhost/tmp\\007\\033]133;B\\007\\033]133;D;4\\007\\033]133;A\\007'\r",
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut events = Vec::new();
        while Instant::now() < deadline {
            events.extend(shell.wait_for_output(Duration::from_millis(25)).unwrap());
            if shell.prompt_ready()
                && events
                    .iter()
                    .any(|event| matches!(event, ShellEvent::CommandFinished(4)))
            {
                break;
            }
        }
        assert!(events.iter().any(
            |event| matches!(event, ShellEvent::Cwd(path) if path == Path::new("/tmp"))
        ));
        assert!(events
            .iter()
            .any(|event| matches!(event, ShellEvent::CommandFinished(4))));
        assert!(shell.prompt_ready());
    }

    #[test]
    fn pty_scrollback_changes_visible_text_and_supports_line_copy() {
        let mut shell = ShellPane::with_shell(Path::new("/"), 3, 40, "/bin/sh".into()).unwrap();
        shell
            .write_input(
                b"printf 'SCROLL_A\\nSCROLL_B\\nSCROLL_C\\nSCROLL_D\\nSCROLL_E\\nEND_OUTPUT_MARKER\\n'\r",
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline
            && !shell.with_screen(|screen| {
                screen
                    .contents()
                    .lines()
                    .any(|line| line.trim() == "END_OUTPUT_MARKER")
            })
        {
            shell.wait_for_output(Duration::from_millis(25)).unwrap();
        }
        let bottom = shell.with_screen(|screen| screen.contents());
        assert!(bottom.contains("END_OUTPUT_MARKER"));
        shell.scrollback_by(1);
        let earlier = shell.with_screen(|screen| screen.contents());
        assert_ne!(bottom, earlier);
        assert!(!shell.copy_lines(0, 1).is_empty());
    }

    #[test]
    fn prompt_ready_falls_back_to_true_when_shell_hooks_are_missing() {
        let mut shell = ShellPane::with_shell(Path::new("/"), 24, 80, "/bin/sh".into()).unwrap();
        // Plain sh never prints OSC 133 markers; tman must still be able to send commands to it.
        shell.wait_for_output(Duration::from_millis(50)).unwrap();
        assert!(shell.prompt_ready());
        shell.write_input(b"printf '\\033[?1049h'\r").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && shell.prompt_ready() {
            shell.wait_for_output(Duration::from_millis(25)).unwrap();
        }
        assert!(!shell.prompt_ready(), "a full-screen program must not count as an idle prompt");
    }

    #[test]
    fn bash_integration_reports_cwd_and_command_status_inside_a_session() {
        if !Path::new("/bin/bash").exists() {
            return;
        }
        // No manual `source`: tman injects its hooks into every bash it starts.
        // Command-line reporting needs PS0 (bash 4.4+); macOS still ships bash 3.2 as /bin/bash.
        let has_ps0 = std::process::Command::new("/bin/bash")
            .args(["-c", "(( BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4) ))"])
            .status()
            .is_ok_and(|status| status.success());
        let dir = std::env::temp_dir().join(format!("tman-bash-hooks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut shell = ShellPane::with_shell(Path::new("/"), 24, 80, "/bin/bash".into()).unwrap();
        let input = format!("cd '{}'; false\r", dir.display());
        shell.write_input(input.as_bytes()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut events = Vec::new();
        while Instant::now() < deadline
            && !(events.iter().any(|event| matches!(event, ShellEvent::CommandFinished(1)))
                && (!has_ps0 || events.iter().any(|event| matches!(event, ShellEvent::CommandLine(_)))))
        {
            events.extend(shell.wait_for_output(Duration::from_millis(25)).unwrap());
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(events.iter().any(|event| matches!(event, ShellEvent::Cwd(path) if *path == dir)));
        assert!(events.iter().any(|event| matches!(event, ShellEvent::CommandFinished(1))));
        if has_ps0 {
            assert!(events.iter().any(
                |event| matches!(event, ShellEvent::CommandLine(line) if line.starts_with("cd ") && line.ends_with("; false"))
            ));
        }
        assert!(shell.prompt_ready());
        assert_eq!(shell.name(), "bash");
    }

    #[test]
    fn integration_files_are_private_and_wrap_the_users_bashrc() {
        use std::os::unix::fs::PermissionsExt;
        let rc = integration_file("bash").unwrap();
        let text = std::fs::read_to_string(&rc).unwrap();
        assert!(text.contains(". ~/.bashrc"));
        assert!(text.contains("_tman_osc_precmd"));
        let mode = std::fs::metadata(rc.parent().unwrap()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        assert!(integration_file("fish").unwrap().ends_with("init.fish"));
        assert!(integration_file("zsh").is_none());
        assert_eq!(fish_quote("/tmp/a b'c"), "'/tmp/a b\\'c'");
    }

    #[test]
    fn osc_events_survive_chunk_boundaries_and_st_termination() {
        let mut parser = OscParser::default();
        let mut events = parser.feed(b"\x1b]633;E;git status -sb\x07\x1b]7;file://localhost/tmp/a%20b\x1b");
        events.extend(parser.feed(
            b"\\\x1b]133;B\x07\x1b]133;D;7\x07\x1b]133;A\x07",
        ));
        assert!(matches!(
            events.as_slice(),
            [
                ReaderEvent::CommandLine(line),
                ReaderEvent::Cwd(path),
                ReaderEvent::CommandStarted,
                ReaderEvent::CommandFinished(7),
                ReaderEvent::PromptReady
            ] if path == Path::new("/tmp/a b") && line == "git status -sb"
        ));
    }

    #[test]
    fn osc_parser_ignores_malformed_and_oversized_sequences() {
        let mut parser = OscParser::default();
        assert!(parser.feed(b"\x1b]7;file://localhost/%XX\x07").is_empty());
        let oversized = format!("\x1b]133;{}\x07", "x".repeat(MAX_OSC_LENGTH + 1));
        assert!(parser.feed(oversized.as_bytes()).is_empty());
        assert!(parser.feed(b"\x1b]133;A\x07").iter().any(|event| matches!(event, ReaderEvent::PromptReady)));
    }
}
