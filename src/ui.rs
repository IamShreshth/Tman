use crate::app::{Action, App, Mode, Overlay};
use crate::config::Config;
use crate::fs::{display_path, shell_quote};
use crate::key::{encode_key, encode_mouse, encode_paste, SessionMode, ToggleKey};
use crate::shell::{ShellEvent, ShellPane};
use crossterm::event::{
    self, MouseButton, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
    MouseEvent, MouseEventKind,
};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{cursor, execute};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{fs::File, path::Path, process::{Command, Stdio}};
use std::os::unix::process::CommandExt;
use std::os::unix::process::ExitStatusExt;
use unicode_width::UnicodeWidthStr;

/// Restores the terminal on every exit path: normal return, `?` error, panic unwind.
struct TermGuard;
impl Drop for TermGuard {
    fn drop(&mut self) {
        restore_terminal();
        crate::shell::cleanup_integration();
    }
}



fn restore_terminal() {
    let _ = disable_raw_mode();
    if let Ok(mut tty) = OpenOptions::new().write(true).open("/dev/tty") {
        let _ = execute!(tty, DisableBracketedPaste, DisableMouseCapture, LeaveAlternateScreen, cursor::Show);
    }
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}

/// Draws on /dev/tty so stdout stays free to carry the result back to the shell widget.
pub fn run() -> io::Result<Option<String>> {
    run_mode(false)
}

pub fn run_overlay() -> io::Result<Option<String>> {
    run_mode(true)
}

fn run_mode(overlay_mode: bool) -> io::Result<Option<String>> {
    if !overlay_mode {
        validate_persistent_environment()?;
    }
    let cfg = Config::load();
    let mut tty = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    let stop = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT, signal_hook::consts::SIGHUP] {
        let _ = signal_hook::flag::register(sig, Arc::clone(&stop));
    }
    install_panic_hook();
    spawn_exit_watchdog(Arc::clone(&stop));
    enable_raw_mode()?;
    let _guard = TermGuard;
    // Bracketed paste: pasted text arrives as one Paste event instead of keystrokes, so it can't
    // trigger HUD hotkeys or run a multi-line paste line by line in the shell.
    execute!(tty, EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste, cursor::Hide)?;
    let mut term = Terminal::new(CrosstermBackend::new(tty.try_clone()?))?;
    let mut app = App::new(cfg, std::env::current_dir()?);
    let toggle_key = ToggleKey::parse(&app.cfg.shell.toggle_key)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid shell.toggle_key: {error}")))?;
    if !overlay_mode && toggle_key.steals_typing() && app.cfg.shell.toggle_key != crate::config::default_toggle_key() {
        app.notice = Some(format!(
            "toggle_key \"{}\" also eats that letter in the shell; set toggle_key = \"ctrl+space\" in {}",
            app.cfg.shell.toggle_key,
            crate::config::path().display()
        ));
    }
    let mut session_mode = SessionMode::Nav;
    let mut panes = Panes::default();
    let mut dragging = false;
    let mut shells = if overlay_mode {
        Vec::new()
    } else {
        let size = term.size()?;
        let (shell_rows, shell_cols) = shell_size(size.width, size.height, panes);
        vec![ShellPane::new(&app.cwd, shell_rows, shell_cols)?]
    };
    let mut active_tab = 0usize;
    let mut copy_mode = None;
    let mut pending: Option<Pending> = None;
    let mut last_click: Option<(Instant, usize)> = None;
    let launch_cwd = app.cwd.clone();
    loop {
        let frame_started = Instant::now();
        if overlay_mode {
            term.draw(|f| draw_legacy_overlay(f, &mut app))?;
            if app.quit || stop.load(Ordering::Relaxed) {
                break;
            }
            let wait = if app.anim() < 1.0 {
                Duration::from_millis(16)
            } else {
                Duration::from_millis(250)
            };
            let Some(ready) = poll_input(&tty, wait)? else {
                stop.store(true, Ordering::Relaxed);
                break;
            };
            if ready {
                if let Event::Key(key) = event::read()? {
                    if key.kind == KeyEventKind::Press {
                        let action = app.on_key(key);
                        dispatch_overlay_action(&mut app, action);
                    }
                }
            }
            continue;
        }
        let size = term.size()?;
        let (shell_rows, shell_cols) = shell_size(size.width, size.height, panes);
        for shell in &mut shells {
            shell.resize(shell_rows, shell_cols)?;
        }
        term.draw(|f| draw(
            f,
            &mut app,
            &shells,
            active_tab,
            session_mode,
            panes,
            copy_mode,
        ))?;
        if app.quit || stop.load(Ordering::Relaxed) { break; }
        let shell = &mut shells[active_tab];
        let wait = if shell.is_exited() {
            Duration::from_millis(250)
        } else {
            Duration::from_millis(16)
        };
        let active_events = shell.wait_for_output(wait)?;
        for event in active_events {
            match event {
                ShellEvent::Cwd(cwd) => app.follow_shell_cwd(cwd),
                ShellEvent::CommandFinished(_status) => app.refresh_after_shell_command(),
                ShellEvent::CommandLine(line) => app.record_shell_command(line),
            }
        }
        let mut refresh_inactive = false;
        for (index, shell) in shells.iter_mut().enumerate() {
            if index != active_tab {
                let events = shell.wait_for_output(Duration::ZERO)?;
                for event in &events {
                    if let ShellEvent::CommandLine(line) = event {
                        app.record_shell_command(line.clone());
                    }
                }
                if shell.cwd() == app.cwd
                    && events
                        .iter()
                        .any(|event| matches!(event, ShellEvent::CommandFinished(_)))
                {
                    refresh_inactive = true;
                }
            }
        }
        if refresh_inactive {
            app.refresh_after_shell_command();
        }
        let mut active_exited = false;
        let mut index = 0;
        while index < shells.len() {
            if shells[index].is_exited() {
                if index == active_tab {
                    active_exited = true;
                }
                shells.remove(index);
                if index < active_tab {
                    active_tab -= 1;
                } else if index == active_tab && active_tab == shells.len() {
                    active_tab = active_tab.saturating_sub(1);
                }
            } else {
                index += 1;
            }
        }
        if shells.is_empty() {
            app.quit = true;
            break;
        }
        if active_exited {
            copy_mode = None;
            app.follow_shell_cwd(shells[active_tab].cwd().to_path_buf());
        }
        // Handle every event that is already waiting, not one per frame, so fast typing and
        // held keys don't lag behind.
        let mut poll_timeout = Duration::from_millis(1);
        for _ in 0..256 {
            if app.quit || shells.is_empty() || stop.load(Ordering::Relaxed) {
                break;
            }
            match poll_input(&tty, poll_timeout)? {
                Some(true) => {}
                Some(false) => break,
                None => {
                    stop.store(true, Ordering::Relaxed);
                    break;
                }
            }
            poll_timeout = Duration::ZERO;
            let input = event::read()?;
            let is_press = matches!(&input, Event::Key(key) if key.kind == KeyEventKind::Press);
            if is_press {
                app.notice = None;
            }
            // A pending "really close/quit?" is confirmed only by the very next key press.
            let confirming = if is_press { pending.take() } else { None };
            let busy: Vec<bool> = shells.iter().map(|shell| !shell.is_exited() && !shell.prompt_ready()).collect();
            let clicked_tab = match &input {
                Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
                    tab_at(&shells, size.width, size.height, mouse.column, mouse.row)
                }
                _ => None,
            };
            let shell = &mut shells[active_tab];
            match input {
                Event::Key(k) if k.kind == KeyEventKind::Press && toggle_key.matches(k)
                    && !matches!(app.overlay, Some(Overlay::Description { .. })) => {
                    copy_mode = None;
                    session_mode = match session_mode {
                        SessionMode::Nav if !panes.shell => {
                            panes.shell = true;
                            SessionMode::Shell
                        }
                        SessionMode::Nav => SessionMode::Shell,
                        SessionMode::Shell => {
                            panes.hud = true;
                            SessionMode::Nav
                        }
                    };
                }

                Event::Key(k) if copy_mode.is_some() && k.kind == KeyEventKind::Press => {
                    let mut selection = copy_mode.unwrap();
                    let rows = shell.with_screen(|screen| screen.size().0);
                    match k.code {
                        KeyCode::Up => selection.cursor = selection.cursor.saturating_sub(1),
                        KeyCode::Down => {
                            selection.cursor =
                                selection.cursor.saturating_add(1).min(rows.saturating_sub(1));
                        }
                        KeyCode::Home => selection.cursor = 0,
                        KeyCode::End => selection.cursor = rows.saturating_sub(1),
                        KeyCode::PageUp => shell.scrollback_by(rows as isize),
                        KeyCode::PageDown => shell.scrollback_by(-(rows as isize)),
                        KeyCode::Char('v') if k.modifiers == KeyModifiers::NONE => {
                            selection.anchor = selection.cursor;
                        }
                        KeyCode::Char('y') if k.modifiers == KeyModifiers::NONE => {
                            let text = shell.copy_lines(selection.anchor, selection.cursor);
                            match copy_to_clipboard(&text) {
                                Ok(()) => {
                                    app.notice = Some("Copied selection to clipboard.".into());
                                    copy_mode = None;
                                }
                                Err(error) => {
                                    app.notice = Some(format!("Clipboard copy failed: {error}"));
                                }
                            }
                        }
                        KeyCode::Esc | KeyCode::Char('q') => copy_mode = None,
                        _ => {}
                    }
                    if copy_mode.is_some() {
                        copy_mode = Some(selection);
                    }
                }
                Event::Key(k) if k.kind == KeyEventKind::Press
                    && !k.modifiers.contains(KeyModifiers::CONTROL)
                    && k.code == KeyCode::Char('h')
                    && app.overlay.is_none()
                    && session_mode == SessionMode::Nav
                    && !app.searching =>
                {
                    if panes.shell {
                        panes.hud = !panes.hud;
                    } else {
                        // Never hide both: with the shell already hidden, swap the two.
                        panes.shell = true;
                        panes.hud = false;
                    }
                    session_mode = if panes.hud {
                        SessionMode::Nav
                    } else {
                        SessionMode::Shell
                    };
                }
                Event::Key(k) if k.kind == KeyEventKind::Press
                    && k.code == KeyCode::Char('S')
                    && !k.modifiers.contains(KeyModifiers::CONTROL)
                    && app.overlay.is_none()
                    && session_mode == SessionMode::Nav
                    && !app.searching =>
                {
                    toggle_shell(&mut panes, &mut session_mode, &mut copy_mode);
                }
                Event::Key(k) if session_mode == SessionMode::Shell
                    && k.kind == KeyEventKind::Press
                    && k.modifiers == KeyModifiers::NONE
                    && matches!(k.code, KeyCode::PageUp | KeyCode::PageDown)
                    && shell.prompt_ready()
                    && !shell.with_screen(vt100::Screen::alternate_screen) =>
                {
                    let rows = shell.with_screen(|screen| screen.size().0) as isize;
                    shell.scrollback_by(if k.code == KeyCode::PageUp { rows } else { -rows });
                }
                Event::Key(k) if session_mode == SessionMode::Shell
                    && matches!(k.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
                {
                    if !toggle_key.matches(k) {
                        let bytes = encode_key(k, shell.application_cursor());
                        shell.write_input(&bytes)?;
                    }
                }
                Event::Key(k) if session_mode == SessionMode::Nav
                    && k.kind == KeyEventKind::Press
                    && k.modifiers == KeyModifiers::CONTROL
                    && matches!(k.code, KeyCode::Char('t' | 'T'))
                    && !app.searching
                    && app.overlay.is_none() =>
                {
                    let (rows, cols) = shell_size(size.width, size.height, panes);
                    shells.push(ShellPane::new(&app.cwd, rows, cols)?);
                    active_tab = shells.len() - 1;
                    copy_mode = None;
                    app.follow_shell_cwd(shells[active_tab].cwd().to_path_buf());
                }
                Event::Key(k) if session_mode == SessionMode::Nav
                    && k.kind == KeyEventKind::Press
                    && k.modifiers == KeyModifiers::CONTROL
                    && matches!(k.code, KeyCode::Char('w' | 'W'))
                    && !app.searching
                    && app.overlay.is_none() =>
                {
                    if busy[active_tab] && confirming != Some(Pending::CloseTab) {
                        pending = Some(Pending::CloseTab);
                        app.notice = Some(format!(
                            "Tab {} is still running something. Ctrl+W again closes it and stops that program; any other key keeps it.",
                            active_tab + 1
                        ));
                        continue;
                    }
                    shells.remove(active_tab);
                    copy_mode = None;
                    if shells.is_empty() {
                        app.quit = true;
                    } else {
                        active_tab = active_tab.min(shells.len() - 1);
                        app.follow_shell_cwd(shells[active_tab].cwd().to_path_buf());
                    }
                }
                Event::Key(k) if session_mode == SessionMode::Nav
                    && k.kind == KeyEventKind::Press
                    && k.modifiers == KeyModifiers::CONTROL
                    && matches!(k.code, KeyCode::Left | KeyCode::Right)
                    && !app.searching
                    && app.overlay.is_none() =>
                {
                    copy_mode = None;
                    active_tab = if k.code == KeyCode::Left {
                        (active_tab + shells.len() - 1) % shells.len()
                    } else {
                        (active_tab + 1) % shells.len()
                    };
                    app.follow_shell_cwd(shells[active_tab].cwd().to_path_buf());
                }
                Event::Key(k) if session_mode == SessionMode::Nav
                    && k.kind == KeyEventKind::Press
                    && k.modifiers == KeyModifiers::NONE
                    && k.code == KeyCode::Char('v')
                    && !app.searching
                    && app.overlay.is_none() =>
                {
                    let row = shell.with_screen(|screen| screen.cursor_position().0);
                    copy_mode = Some(CopyMode { anchor: row, cursor: row });
                }
                Event::Key(k) if session_mode == SessionMode::Nav
                    && k.kind == KeyEventKind::Press
                    && k.modifiers == KeyModifiers::NONE
                    && k.code == KeyCode::Char('C')
                    && app.overlay.is_none()
                    && !app.searching =>
                {
                    let command = format!("cd -- {}", shell_quote(&app.cwd.to_string_lossy()));
                    send_to_shell(&mut app, &mut *shell, &mut session_mode, &command, true)?;
                }
                Event::Key(k) if session_mode == SessionMode::Nav && k.kind == KeyEventKind::Press => {
                    let action = app.on_key(k);
                    let running = busy.iter().filter(|&&busy| busy).count();
                    match action {
                        Action::Quit if is_focus_shell_key(k) => {
                            session_mode = SessionMode::Shell;
                        }
                        Action::Quit | Action::Cd(_)
                            if running > 0 && confirming != Some(Pending::Quit(k.code)) =>
                        {
                            pending = Some(Pending::Quit(k.code));
                            app.notice = Some(format!(
                                "{running} tab{} still running something. Press {} again to quit and stop {}; any other key cancels.",
                                if running == 1 { " is" } else { "s are" },
                                key_label(k.code),
                                if running == 1 { "it" } else { "them" },
                            ));
                        }
                        action => apply_action(&mut app, shell, &mut session_mode, action, &mut term, &mut tty)?,
                    }
                }
                Event::Paste(text) if session_mode == SessionMode::Shell => {
                    let bytes = encode_paste(&text, shell.bracketed_paste());
                    shell.write_input(&bytes)?;
                }
                Event::Paste(text) if session_mode == SessionMode::Nav => app.paste(&text),
                Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && app.overlay.is_none()
                    && on_shell_button(size.width, size.height, panes.shell, mouse.column, mouse.row) =>
                {
                    toggle_shell(&mut panes, &mut session_mode, &mut copy_mode);
                }
                Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && app.overlay.is_none()
                    && body_area(size.width, size.height)
                        .is_some_and(|body| on_divider(body, panes, mouse.column, mouse.row)) =>
                {
                    dragging = true;
                }
                Event::Mouse(mouse) if dragging && mouse.kind == MouseEventKind::Drag(MouseButton::Left) => {
                    if let Some(body) = body_area(size.width, size.height) {
                        panes.split = split_at(body, mouse.column, mouse.row);
                    }
                }
                Event::Mouse(mouse) if dragging && mouse.kind == MouseEventKind::Up(MouseButton::Left) => {
                    dragging = false;
                }
                Event::Mouse(_) if clicked_tab.is_some() && app.overlay.is_none() => {
                    if let Some(index) = clicked_tab {
                        copy_mode = None;
                        active_tab = index;
                        app.follow_shell_cwd(shells[active_tab].cwd().to_path_buf());
                    }
                }
                Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && panes.hud
                    && app.overlay.is_none()
                    && copy_mode.is_none()
                    && list_row(&app, mouse).is_some() =>
                {
                    // Click selects a HUD row (and focuses the HUD); a second click on it opens it.
                    session_mode = SessionMode::Nav;
                    let index = app.state.offset() + list_row(&app, mouse).unwrap_or(0);
                    if app.select_row(index) {
                        let double = last_click
                            .is_some_and(|(at, row)| row == index && at.elapsed() < Duration::from_millis(400));
                        last_click = if double { None } else { Some((Instant::now(), index)) };
                        if double {
                            let action = app.on_key(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                            apply_action(&mut app, shell, &mut session_mode, action, &mut term, &mut tty)?;
                        }
                    }
                }
                Event::Mouse(mouse) if panes.hud
                    && app.overlay.is_none()
                    && matches!(mouse.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown)
                    && list_row(&app, mouse).is_some() =>
                {
                    app.scroll_selection(if mouse.kind == MouseEventKind::ScrollUp { -3 } else { 3 });
                }
                Event::Mouse(mouse) if copy_mode.is_some()
                    && matches!(mouse.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) =>
                {
                    shell.scrollback_by(if mouse.kind == MouseEventKind::ScrollUp { 5 } else { -5 });
                }
                Event::Mouse(mouse) if is_shell_area(mouse, shell_pane_area(size.width, size.height, panes))
                    && session_mode == SessionMode::Shell
                    && shell.mouse_protocol_mode() != vt100::MouseProtocolMode::None =>
                {
                    let area = shell_pane_area(size.width, size.height, panes);
                    let mouse = localize_mouse(mouse, area);
                    let bytes = encode_mouse(mouse, shell.mouse_protocol_encoding());
                    shell.write_input(&bytes)?;
                }
                Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && session_mode == SessionMode::Nav
                    && copy_mode.is_none()
                    && app.overlay.is_none()
                    && is_shell_area(mouse, shell_pane_area(size.width, size.height, panes)) =>
                {
                    session_mode = SessionMode::Shell;
                }
                Event::Mouse(mouse) if is_shell_area(mouse, shell_pane_area(size.width, size.height, panes))
                    && matches!(mouse.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) =>
                {
                    shell.scrollback_by(if mouse.kind == MouseEventKind::ScrollUp { 5 } else { -5 });
                }
                Event::Resize(width, height) => {
                    let (rows, cols) = shell_size(width, height, panes);
                    for shell in &mut shells {
                        shell.resize(rows, cols)?;
                    }
                }
                _ => {}
            }
        }

        if app.quit {
            break;
        }
        let remaining = Duration::from_millis(16).saturating_sub(frame_started.elapsed());
        if !remaining.is_zero() {
            std::thread::sleep(remaining);
        }
    }
    if !overlay_mode && app.result.is_none() && !stop.load(Ordering::Relaxed) {
        app.result = cd_on_quit(app.cfg.shell.cd_on_quit, &launch_cwd, shells.get(active_tab).map(ShellPane::cwd));
    }
    Ok(app.result.take())
}

/// Waits up to `timeout` for terminal input. `None` means the terminal is gone (window closed).
///
/// crossterm 0.27 spins forever inside `event::poll` once the tty is hung up (its read loop never
/// breaks on EOF/EIO), so check the tty ourselves first and only hand crossterm a zero timeout.
fn poll_input(tty: &File, timeout: Duration) -> io::Result<Option<bool>> {
    use std::os::unix::io::AsRawFd;
    // Watch the descriptor crossterm reads: stdin when it is a terminal, else /dev/tty.
    let fd = if unsafe { libc::isatty(libc::STDIN_FILENO) } == 1 { libc::STDIN_FILENO } else { tty.as_raw_fd() };
    poll_input_fd(fd, timeout)
}

fn poll_input_fd(fd: std::os::unix::io::RawFd, timeout: Duration) -> io::Result<Option<bool>> {
    let mut pollfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    let millis = timeout.as_millis().min(i32::MAX as u128) as i32;
    let result = unsafe { libc::poll(&mut pollfd, 1, millis) };
    if result < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    if pollfd.revents & libc::POLLNVAL != 0 {
        // This descriptor can't be polled (macOS can't poll /dev/tty): let crossterm wait as before;
        // the exit watchdog still covers a hang-up.
        return event::poll(timeout).map(Some);
    }
    if pollfd.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
        return Ok(None);
    }
    // Always ask crossterm too: it may hold events from an earlier read even when the tty is idle.
    event::poll(Duration::ZERO).map(Some)
}

/// Safety net: once SIGHUP/SIGTERM/SIGINT arrives, tman must be gone within a few seconds even if
/// something (a stuck library call, a child that won't die) blocks the normal shutdown.
fn spawn_exit_watchdog(stop: Arc<AtomicBool>) {
    let _ = std::thread::Builder::new().name("tman-exit-watchdog".into()).spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_secs(3));
        restore_terminal();
        crate::shell::cleanup_integration();
        std::process::exit(129);
    });
}

/// When tman quits, leave the user's terminal in the folder the embedded shell was in.
fn cd_on_quit(enabled: bool, launch_cwd: &Path, shell_cwd: Option<&Path>) -> Option<String> {
    let cwd = shell_cwd.filter(|cwd| enabled && *cwd != launch_cwd && cwd.is_dir())?;
    Some(format!("x:cd -- {}", shell_quote(&cwd.to_string_lossy())))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Pending {
    CloseTab,
    Quit(KeyCode),
}

fn key_label(code: KeyCode) -> String {
    match code {
        KeyCode::Char(c) => c.to_string(),
        KeyCode::Esc => "Esc".into(),
        other => format!("{other:?}"),
    }
}

/// Runs what the HUD asked for: commands go into the embedded shell, the rest is handled in place.
fn apply_action(
    app: &mut App,
    shell: &mut ShellPane,
    session_mode: &mut SessionMode,
    action: Action,
    term: &mut Terminal<CrosstermBackend<File>>,
    tty: &mut File,
) -> io::Result<()> {
    match action {
        Action::Run(command) => send_to_shell(app, shell, session_mode, &command, true),
        Action::Insert(command) => send_to_shell(app, shell, session_mode, &command, false),
        action => dispatch_action(app, action, |cwd, command| suspend_run(cwd, command, term, tty)),
    }
}

/// Which tab label (if any) is under the mouse. Mirrors the layout in `draw` / `draw_tab_bar`.
fn tab_at(shells: &[ShellPane], width: u16, height: u16, column: u16, row: u16) -> Option<usize> {
    if width < 40 || height < 10 || row != 3 {
        return None;
    }
    let mut x = 0u16;
    for (index, shell) in shells.iter().enumerate() {
        let w = UnicodeWidthStr::width(tab_label(index, shell.name()).as_str()) as u16;
        if column >= x && column < x + w {
            return Some(index);
        }
        x += w;
    }
    None
}

fn shell_button_label(shell_visible: bool) -> &'static str {
    if shell_visible { " ◧ hide shell " } else { " ▣ show shell " }
}

/// True when (column, row) is on the hide/show shell button at the right end of the tab bar.
fn on_shell_button(width: u16, height: u16, shell_visible: bool, column: u16, row: u16) -> bool {
    if width < 40 || height < 10 || row != 3 {
        return false;
    }
    let w = UnicodeWidthStr::width(shell_button_label(shell_visible)) as u16;
    column >= width.saturating_sub(w) && column < width
}

fn tab_label(index: usize, name: &str) -> String {
    format!(" {} {} ", index + 1, name)
}

/// Hides or shows the shell pane. With it hidden only the HUD is drawn (the shell keeps running).
fn toggle_shell(panes: &mut Panes, session_mode: &mut SessionMode, copy_mode: &mut Option<CopyMode>) {
    panes.shell = !panes.shell;
    *copy_mode = None;
    if panes.shell {
        return;
    }
    panes.hud = true;
    *session_mode = SessionMode::Nav;
}

/// Row (relative to the first visible item) of the HUD list under the mouse.
fn list_row(app: &App, mouse: MouseEvent) -> Option<usize> {
    let area = app.list_area?;
    let inside = mouse.column >= area.x
        && mouse.column < area.x + area.width
        && mouse.row >= area.y
        && mouse.row < area.y + area.height;
    inside.then(|| usize::from(mouse.row - area.y))
}

fn validate_persistent_environment() -> io::Result<()> {
    let shell = std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/zsh".into());
    let name = Path::new(&shell).file_name().and_then(|name| name.to_str()).unwrap_or("");
    if !is_supported_session_shell(name) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("persistent sessions support zsh, bash and fish (SHELL is {name:?}); use --overlay"),
        ));
    }
    Ok(())
}

fn is_supported_session_shell(name: &str) -> bool {
    matches!(name, "zsh" | "bash" | "fish")
}

/// Keys that would quit the HUD on their own, but inside a persistent session should only hand focus
/// back to the shell: a stray Esc or Ctrl+C must not kill every shell tab (and what runs in them).
fn is_focus_shell_key(key: event::KeyEvent) -> bool {
    key.code == KeyCode::Esc
        || (key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c'))
}

fn send_to_shell(
    app: &mut App,
    shell: &mut ShellPane,
    session_mode: &mut SessionMode,
    text: &str,
    execute: bool,
) -> io::Result<()> {
    if !shell.prompt_ready() || shell.is_exited() {
        app.notice = Some(
            "Shell is busy (a program is running); input not sent.".into(),
        );
        return Ok(());
    }
    // Ctrl+E Ctrl+U: clear whatever is half-typed at the prompt so the command isn't glued onto
    // it (the cleared text stays in the kill ring: Ctrl+Y brings it back).
    let mut input = b"\x05\x15".to_vec();
    input.extend_from_slice(text.as_bytes());
    if execute {
        input.push(b'\r');
    }
    shell.write_input(&input)?;
    *session_mode = SessionMode::Shell;
    Ok(())
}

fn dispatch_action(
    app: &mut App,
    action: Action,
    mut run: impl FnMut(&Path, &str) -> io::Result<()>,
) -> io::Result<()> {
    match action {
        Action::None => {}
        Action::Cd(path) => {
            app.result = Some(format!("x:cd -- {}", shell_quote(&path.to_string_lossy())));
            app.quit = true;
        }
        Action::Run(command) => {
            run(&app.cwd, &command)?;
        }
        Action::Insert(command) => {
            app.result = Some(format!("i:{command}"));
            app.quit = true;
        }
        Action::Quit => app.quit = true,
    }
    Ok(())
}

fn dispatch_overlay_action(app: &mut App, action: Action) {
    match action {
        Action::None => {}
        Action::Cd(path) => {
            app.result = Some(format!("x:cd -- {}", shell_quote(&path.to_string_lossy())));
            app.quit = true;
        }
        Action::Run(command) => {
            app.result = Some(format!("x:{command}"));
            app.quit = true;
        }
        Action::Insert(command) => {
            app.result = Some(format!("i:{command}"));
            app.quit = true;
        }
        Action::Quit => app.quit = true,
    }
}

fn suspend_run(
    cwd: &Path,
    command: &str,
    term: &mut Terminal<CrosstermBackend<File>>,
    tty: &mut File,
) -> io::Result<()> {
    disable_raw_mode()?;
    execute!(tty, LeaveAlternateScreen, cursor::Show)?;

    let command_result = run_child(cwd, command, tty);
    let prompt_result = match &command_result {
        Ok(code) => writeln!(tty, "\r\n[exit {code}] press any key to return to tman"),
        Err(error) => writeln!(tty, "\r\ntman: {error}"),
    };
    let wait_result = if command_result.is_ok() {
        enable_raw_mode().and_then(|()| wait_for_key())
    } else {
        Ok(())
    };
    let raw_mode_result = enable_raw_mode();
    let screen_result = execute!(tty, EnterAlternateScreen, cursor::Hide);
    let clear_result = term.clear();

    prompt_result?;
    raw_mode_result?;
    screen_result?;
    clear_result?;
    wait_result?;
    command_result.map(|_| ())
}

fn run_child(cwd: &Path, command: &str, tty: &File) -> io::Result<i32> {
    let shell = std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/sh".into());
    let mut child = Command::new(shell);
    child
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::from(tty.try_clone()?))
        .stdout(Stdio::from(tty.try_clone()?))
        .stderr(Stdio::from(tty.try_clone()?));
    unsafe {
        child.pre_exec(|| {
            if libc::signal(libc::SIGINT, libc::SIG_DFL) == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let _sigint_guard = SigintGuard::ignore()?;
    let status = child.status()?;
    Ok(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0)))
}

fn wait_for_key() -> io::Result<()> {
    loop {
        if let Event::Key(key) = event::read()? {
            if key.kind == KeyEventKind::Press {
                return Ok(());
            }
        }
    }
}

struct SigintGuard(libc::sighandler_t);

impl SigintGuard {
    fn ignore() -> io::Result<Self> {
        let previous = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
        if previous == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(previous))
    }
}

impl Drop for SigintGuard {
    fn drop(&mut self) {
        unsafe {
            libc::signal(libc::SIGINT, self.0);
        }
    }
}

fn parse_hex(s: &str) -> Option<Color> {
    let s = s.strip_prefix('#').unwrap_or(s);
    if s.len() == 6 {
        let r = u8::from_str_radix(&s[0..2], 16).ok()?;
        let g = u8::from_str_radix(&s[2..4], 16).ok()?;
        let b = u8::from_str_radix(&s[4..6], 16).ok()?;
        Some(Color::Rgb(r, g, b))
    } else {
        None
    }
}

fn accent(app: &App) -> Color {
    let s = app.cfg.ui.accent.trim().to_lowercase();
    if let Some(c) = parse_hex(&s) {
        return c;
    }
    match s.as_str() {
        "blue" => Color::Rgb(90, 160, 255),
        "green" => Color::Rgb(80, 220, 150),
        "magenta" => Color::Rgb(200, 120, 255),
        "yellow" => Color::Rgb(240, 200, 90),
        "red" | "crimson" => Color::Rgb(255, 95, 105),
        "orange" | "amber" => Color::Rgb(255, 150, 60),
        "purple" | "violet" => Color::Rgb(175, 110, 255),
        "pink" | "rose" => Color::Rgb(255, 120, 190),
        "peach" => Color::Rgb(255, 180, 140),
        "teal" => Color::Rgb(60, 220, 200),
        "white" | "monochrome" => Color::Rgb(235, 240, 245),
        _ => Color::Rgb(70, 215, 230), // cyan
    }
}

fn sel_bg(acc: Color) -> Color {
    match acc {
        Color::Rgb(r, g, b) => Color::Rgb(r / 6 + 10, g / 6 + 10, b / 6 + 10),
        _ => Color::Rgb(20, 44, 56),
    }
}

const DIM: Color = Color::Rgb(110, 120, 135);

fn block<'a>(title: String, c: Color) -> Block<'a> {
    Block::default().borders(Borders::ALL).border_type(BorderType::Rounded)
        .border_style(Style::default().fg(c)).title(Span::styled(format!(" {title} "), Style::default().fg(c).add_modifier(Modifier::BOLD)))
}

fn draw(
    f: &mut Frame,
    app: &mut App,
    shells: &[ShellPane],
    active_tab: usize,
    session_mode: SessionMode,
    panes: Panes,
    copy_mode: Option<CopyMode>,
) {
    let area = f.size();
    let acc = accent(app);
    if area.width < 40 || area.height < 10 {
        f.render_widget(Paragraph::new("terminal too small").style(Style::default().fg(DIM)), area);
        return;
    }
    let rows = Layout::default().direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(area);

    // header: where am I
    let mut h = vec![Span::styled(display_path(&app.cwd), Style::default().add_modifier(Modifier::BOLD))];
    if let Some(g) = &app.git {
        h.push(Span::styled(format!("   ⎇ {}", g.branch), Style::default().fg(Color::Rgb(80, 220, 150))));
        if g.ahead > 0 || g.behind > 0 {
            h.push(Span::styled(format!(" ↑{} ↓{}", g.ahead, g.behind), Style::default().fg(acc)));
        }
        h.push(Span::styled(format!("  +{} ~{} ?{}", g.staged, g.modified, g.untracked), Style::default().fg(DIM)));
    }
    let mode_label = match (copy_mode, session_mode) {
        (Some(_), _) => "COPY",
        (None, SessionMode::Nav) => "NAV",
        (None, SessionMode::Shell) => "SHELL",
    };
    f.render_widget(
        Paragraph::new(Line::from(h)).block(block(format!("tman · {mode_label}"), acc)),
        rows[0],
    );

    draw_tab_bar(f, shells, active_tab, rows[1], acc, panes.shell);
    let (shell_area, hud_area) = main_areas(rows[2], panes);
    let selected_rows = copy_mode.map(|mode| {
        (
            mode.anchor.min(mode.cursor),
            mode.anchor.max(mode.cursor),
            mode.cursor,
        )
    });
    if let Some(shell_area) = shell_area {
        draw_shell(
            f,
            &shells[active_tab],
            shell_area,
            acc,
            !panes.hud || session_mode == SessionMode::Shell || copy_mode.is_some(),
            selected_rows,
        );
    }
    if let Some(hud_area) = hud_area {
        draw_hud(
            f,
            app,
            hud_area,
            acc,
            session_mode == SessionMode::Nav && copy_mode.is_none(),
        );
    }

    f.render_widget(
        Paragraph::new(if copy_mode.is_some() {
            copy_footer(app)
        } else {
            footer(app, acc, rows[3].width, session_mode, panes)
        }),
        rows[3],
    );
    if let Some(ov) = &app.overlay { draw_overlay(f, ov, acc, area); }
}

#[derive(Clone, Copy)]
struct CopyMode {
    anchor: u16,
    cursor: u16,
}

fn draw_tab_bar(f: &mut Frame, shells: &[ShellPane], active_tab: usize, area: Rect, accent: Color, shell_visible: bool) {
    let label = shell_button_label(shell_visible);
    let w = (UnicodeWidthStr::width(label) as u16).min(area.width);
    let button = Rect { x: area.right() - w, width: w, ..area };
    f.render_widget(
        Paragraph::new(Span::styled(label, Style::default().fg(accent).add_modifier(Modifier::BOLD))),
        button,
    );
    let area = Rect { width: area.width - w, ..area };
    let tabs = shells.iter().enumerate().map(|(index, shell)| {
        let label = tab_label(index, shell.name());
        let style = if index == active_tab {
            Style::default().fg(Color::Black).bg(accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(DIM)
        };
        Span::styled(label, style)
    });
    f.render_widget(Paragraph::new(Line::from_iter(tabs)), area);
}

fn draw_legacy_overlay(f: &mut Frame, app: &mut App) {
    let area = f.size();
    if area.width < 40 || area.height < 10 {
        f.render_widget(
            Paragraph::new("terminal too small").style(Style::default().fg(DIM)),
            area,
        );
        return;
    }
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(3), Constraint::Length(1)])
        .split(area);
    let acc = accent(app);
    let mut header = vec![Span::styled(
        display_path(&app.cwd),
        Style::default().add_modifier(Modifier::BOLD),
    )];
    if let Some(git) = &app.git {
        header.push(Span::styled(
            format!("   ⎇ {}", git.branch),
            Style::default().fg(Color::Rgb(80, 220, 150)),
        ));
        header.push(Span::styled(
            format!("  +{} ~{} ?{}", git.staged, git.modified, git.untracked),
            Style::default().fg(DIM),
        ));
    }
    f.render_widget(
        Paragraph::new(Line::from(header)).block(block("tman · OVERLAY".into(), acc)),
        rows[0],
    );
    draw_hud(f, app, rows[1], acc, true);
    f.render_widget(
        Paragraph::new(hud_footer(app, acc, rows[2].width)),
        rows[2],
    );
    if let Some(overlay) = &app.overlay {
        draw_overlay(f, overlay, acc, area);
    }
}

/// Which panes are shown and where the divider between them sits.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Panes {
    hud: bool,
    shell: bool,
    /// The shell's share of the body, in thousandths. Changed by dragging the divider.
    split: u16,
}

impl Default for Panes {
    fn default() -> Self {
        Panes { hud: true, shell: true, split: 660 }
    }
}

const MIN_SPLIT: u16 = 150;
const MAX_SPLIT: u16 = 850;

/// Shell and HUD rectangles inside `body`; a hidden pane gets `None`.
fn main_areas(body: Rect, panes: Panes) -> (Option<Rect>, Option<Rect>) {
    match (panes.shell, panes.hud) {
        (true, false) | (false, false) => return (Some(body), None),
        (false, true) => return (None, Some(body)),
        (true, true) => {}
    }
    let split = u32::from(panes.split.clamp(MIN_SPLIT, MAX_SPLIT));
    if body.width >= 100 {
        let shell_w = (u32::from(body.width) * split / 1000) as u16;
        let shell = Rect { width: shell_w, ..body };
        let hud = Rect { x: body.x + shell_w, width: body.width - shell_w, ..body };
        (Some(shell), Some(hud))
    } else {
        let shell_h = (u32::from(body.height) * split / 1000) as u16;
        let shell = Rect { height: shell_h, ..body };
        let hud = Rect { y: body.y + shell_h, height: body.height - shell_h, ..body };
        (Some(shell), Some(hud))
    }
}

/// True when (column, row) is on the border between the shell and the HUD.
fn on_divider(body: Rect, panes: Panes, column: u16, row: u16) -> bool {
    let (Some(shell), Some(hud)) = main_areas(body, panes) else { return false };
    if body.width >= 100 {
        (row >= body.y && row < body.bottom()) && (column + 1 == shell.right() || column == hud.x)
    } else {
        (column >= body.x && column < body.right()) && (row + 1 == shell.bottom() || row == hud.y)
    }
}

/// The split (in thousandths) that puts the divider under the mouse.
fn split_at(body: Rect, column: u16, row: u16) -> u16 {
    let (pos, start, len) = if body.width >= 100 {
        (column, body.x, body.width)
    } else {
        (row, body.y, body.height)
    };
    let offset = u32::from(pos.saturating_sub(start)) + 1;
    ((offset * 1000 / u32::from(len.max(1))) as u16).clamp(MIN_SPLIT, MAX_SPLIT)
}

fn draw_hud(f: &mut Frame, app: &mut App, area: Rect, accent: Color, focused: bool) {
    let border = if focused { accent } else { DIM };
    let title = if focused { "HUD · FOCUS" } else { "HUD" };
    let panel = block(title.into(), border);
    let inner = panel.inner(area);
    f.render_widget(panel, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let preview_percent = (app.anim() * 38.0) as u16;
    if app.cfg.ui.preview && inner.height >= 10 && preview_percent > 0 {
        let panes = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage(100 - preview_percent),
                Constraint::Percentage(preview_percent),
            ])
            .split(inner);
        draw_list(f, app, panes[0], accent, focused);
        draw_preview(f, app, panes[1], accent);
    } else if app.cfg.ui.preview && inner.width >= 70 && inner.height >= 5 {
        let panes = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
            .split(inner);
        draw_list(f, app, panes[0], accent, focused);
        draw_preview(f, app, panes[1], accent);
    } else {
        draw_list(f, app, inner, accent, focused);
    }
}

fn draw_preview(f: &mut Frame, app: &mut App, area: Rect, accent: Color) {
    let title = if app.mode == Mode::Menu {
        "MISSION CONTROL".to_string()
    } else {
        format!("PREVIEW  {}", app.preview.title.chars().take(40).collect::<String>())
    };
    let panel = block(title, DIM);
    if let Some(path) = app.preview_image.clone() {
        let inner = panel.inner(area);
        let cache_hit = app.image_cache.as_ref().is_some_and(|(p, w, h, _)| p == &path && *w == inner.width && *h == inner.height);
        if !cache_hit && inner.width > 0 && inner.height > 0 {
            let lines = render_image_halfblocks(&path, inner.width, inner.height);
            app.image_cache = Some((path, inner.width, inner.height, lines));
        }
        let lines = app.image_cache.as_ref().map(|(_, _, _, l)| l.clone()).unwrap_or_default();
        f.render_widget(Paragraph::new(lines).block(panel), area);
        return;
    }
    let lines: Vec<Line> = app.preview.lines.iter().map(|l| style_preview_line(l, accent)).collect();
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(panel),
        area,
    );
}

// ponytail: decodes synchronously on cache miss; move to a background thread if large images stall scrolling
fn render_image_halfblocks(path: &Path, w: u16, h: u16) -> Vec<Line<'static>> {
    let img = match image::open(path) {
        Ok(img) => img,
        Err(e) => return vec![Line::from(format!("(cannot preview image: {e})"))],
    };
    let (iw, ih) = (img.width() as f32, img.height() as f32);
    let scale = (w as f32 / iw).min((h as f32 * 2.0) / ih);
    let tw = (iw * scale).round().max(1.0) as u32;
    let th = (ih * scale).round().max(1.0) as u32;
    let rgba = img.resize_exact(tw, th, image::imageops::FilterType::Triangle).to_rgba8();
    let mut lines = Vec::with_capacity((th as usize).div_ceil(2));
    for y in (0..th).step_by(2) {
        let mut spans = Vec::with_capacity(tw as usize);
        for x in 0..tw {
            let top = rgba.get_pixel(x, y);
            let bot = if y + 1 < th { rgba.get_pixel(x, y + 1) } else { top };
            spans.push(Span::styled(
                "▀",
                Style::default()
                    .fg(Color::Rgb(top[0], top[1], top[2]))
                    .bg(Color::Rgb(bot[0], bot[1], bot[2])),
            ));
        }
        lines.push(Line::from(spans));
    }
    lines
}

fn draw_shell(
    f: &mut Frame,
    shell: &ShellPane,
    area: Rect,
    accent: Color,
    focused: bool,
    selected_rows: Option<(u16, u16, u16)>,
) {
    let title = match shell.exit_code() {
        Some(code) => format!("SHELL EXITED ({code})"),
        None if focused => "SHELL · FOCUS".to_string(),
        None => "SHELL".to_string(),
    };
    let panel = block(title, if focused { accent } else { DIM });
    let inner = panel.inner(area);
    f.render_widget(panel, area);
    let truecolor = crate::shell::supports_truecolor();
    let cursor = shell.with_screen(|screen| {
        let (rows, cols) = screen.size();
        let buffer = f.buffer_mut();
        for row in 0..rows.min(inner.height) {
            for col in 0..cols.min(inner.width) {
                let Some(cell) = screen.cell(row, col) else { continue };
                let (mut fg, mut bg) = (
                    vt_color(cell.fgcolor(), truecolor),
                    vt_color(cell.bgcolor(), truecolor),
                );
                if cell.inverse() {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if let Some((first, last, cursor)) = selected_rows {
                    if (first..=last).contains(&row) {
                        bg = if row == cursor {
                            Color::Rgb(75, 95, 125)
                        } else {
                            Color::Rgb(48, 62, 82)
                        };
                    }
                }
                let mut style = Style::default().fg(fg).bg(bg);
                if cell.bold() { style = style.add_modifier(Modifier::BOLD); }
                if cell.dim() { style = style.add_modifier(Modifier::DIM); }
                if cell.italic() { style = style.add_modifier(Modifier::ITALIC); }
                if cell.underline() { style = style.add_modifier(Modifier::UNDERLINED); }
                let x = inner.x + col;
                let y = inner.y + row;
                buffer.set_style(Rect { x, y, width: 1, height: 1 }, style);
                if !cell.is_wide_continuation() && !cell.contents().is_empty() {
                    buffer.set_stringn(x, y, cell.contents(), inner.right().saturating_sub(x) as usize, style);
                }
            }
        }
        if screen.hide_cursor() || screen.scrollback() > 0 {
            None
        } else {
            let (row, col) = screen.cursor_position();
            (row < inner.height && col < inner.width).then_some((inner.x + col, inner.y + row))
        }
    });
    if let Some((x, y)) = cursor {
        f.set_cursor(x, y);
    }
}

fn vt_color(color: vt100::Color, truecolor: bool) -> Color {
    match color {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(index) => Color::Indexed(index),
        vt100::Color::Rgb(red, green, blue) if truecolor => Color::Rgb(red, green, blue),
        vt100::Color::Rgb(red, green, blue) => {
            let red = (u16::from(red) * 5 + 127) / 255;
            let green = (u16::from(green) * 5 + 127) / 255;
            let blue = (u16::from(blue) * 5 + 127) / 255;
            Color::Indexed((16 + 36 * red + 6 * green + blue) as u8)
        }
    }
}

/// The area between the tab bar and the footer, or `None` when the terminal is too small to lay out.
fn body_area(width: u16, height: u16) -> Option<Rect> {
    if width < 40 || height < 10 {
        return None;
    }
    let rows = Layout::default().direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(Rect::new(0, 0, width, height));
    Some(rows[2])
}

fn shell_size(width: u16, height: u16, panes: Panes) -> (u16, u16) {
    let Some(body) = body_area(width, height) else {
        return (height.max(5), width.max(20));
    };
    // A hidden shell keeps running at the size it would have on its own.
    let shell_area = main_areas(body, panes).0.unwrap_or(body);
    let inner = block("SHELL".into(), Color::Reset).inner(shell_area);
    (inner.height.max(1), inner.width.max(1))
}

/// Where the shell is drawn; empty when it is hidden.
fn shell_pane_area(width: u16, height: u16, panes: Panes) -> Rect {
    match body_area(width, height) {
        Some(body) => main_areas(body, panes).0.unwrap_or_default(),
        None => Rect::new(0, 0, width, height),
    }
}

fn is_shell_area(mouse: MouseEvent, area: Rect) -> bool {
    mouse.column >= area.x
        && mouse.column < area.x.saturating_add(area.width)
        && mouse.row >= area.y
        && mouse.row < area.y.saturating_add(area.height)
}

fn localize_mouse(mut mouse: MouseEvent, area: Rect) -> MouseEvent {
    let inner = block("SHELL".into(), Color::Reset).inner(area);
    mouse.column = mouse.column.saturating_sub(inner.x);
    mouse.row = mouse.row.saturating_sub(inner.y);
    mouse
}

fn copy_to_clipboard(text: &str) -> io::Result<()> {
    let tool = crate::app::clipboard().ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "no clipboard tool found (install wl-clipboard, xclip or xsel)")
    })?;
    let mut parts = tool.split_whitespace();
    let program = parts.next().unwrap_or(tool);
    let mut child = Command::new(program).args(parts).stdin(Stdio::piped()).stdout(Stdio::null()).spawn()?;
    let mut stdin = child.stdin.take().ok_or_else(|| {
        io::Error::new(io::ErrorKind::BrokenPipe, format!("{program} did not accept standard input"))
    })?;
    let write_result = stdin.write_all(text.as_bytes());
    drop(stdin);
    let status = child.wait()?;
    write_result?;
    if !status.success() {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("{program} exited with status {status}"),
        ));
    }
    Ok(())
}

fn style_preview_line(l: &str, acc: Color) -> Line<'static> {
    let s = if l.starts_with("━━━") { Style::default().fg(acc).add_modifier(Modifier::BOLD) }
        else if l.starts_with('+') && !l.starts_with("+++") { Style::default().fg(Color::Rgb(80, 220, 150)) }
        else if l.starts_with('-') && !l.starts_with("---") { Style::default().fg(Color::Rgb(240, 100, 100)) }
        else if l.starts_with("[WARN]") || l.starts_with("WARNING:") { Style::default().fg(Color::Rgb(240, 200, 90)).add_modifier(Modifier::BOLD) }
        else if l.starts_with('▸') { Style::default().fg(acc) }
        else if l.starts_with("  Power:") || l.starts_with("  RAM:") || l.starts_with("  Uptime:") || l.starts_with("  Disk:") || l.starts_with("  Load:") {
            Style::default().fg(Color::Rgb(220, 225, 235))
        }
        else { Style::default() };
    Line::styled(l.to_string(), s)
}

fn draw_list(f: &mut Frame, app: &mut App, area: Rect, acc: Color, focused: bool) {
    let title = match &app.mode { Mode::Menu => "ACTIONS".to_string(), m => m.title().to_string() };
    let b = block(title, if focused { acc } else { DIM });
    let inner = b.inner(area);
    f.render_widget(b, area);
    let (list_area, input_area) = if app.searching {
        let s = Layout::default().direction(Direction::Vertical).constraints([Constraint::Min(1), Constraint::Length(1)]).split(inner);
        (s[0], Some(s[1]))
    } else { (inner, None) };
    app.list_area = Some(list_area);

    let wide = list_area.width > 50;
    let pad = if wide { app.filtered.iter().filter(|&&i| !app.items[i].desc.is_empty()).map(|&i| UnicodeWidthStr::width(app.items[i].name.as_str())).max().unwrap_or(0).min(28) } else { 0 };
    let items: Vec<ListItem> = app.filtered.iter().map(|&i| {
        let a = &app.items[i];
        let name_style = if a.is_dir { Style::default().fg(acc) } else if a.icon == "!" { Style::default().fg(Color::Rgb(240, 100, 100)) } else { Style::default() };
        let mut sp = vec![Span::styled(format!("{} ", a.icon), Style::default().fg(DIM))];
        if app.query.is_empty() {
            sp.push(Span::styled(a.name.clone(), name_style));
        } else {
            let hits = crate::fuzzy::matched_indices(&app.query, &a.name);
            let hi = name_style.fg(acc).add_modifier(Modifier::BOLD);
            for (idx, ch) in a.name.chars().enumerate() {
                sp.push(Span::styled(ch.to_string(), if hits.binary_search(&idx).is_ok() { hi } else { name_style }));
            }
        }
        if wide && !a.desc.is_empty() {
            let short = a.desc.lines().next().unwrap_or("");
            let gap = pad.saturating_sub(UnicodeWidthStr::width(a.name.as_str())) + 2;
            sp.push(Span::styled(format!("{}{}", " ".repeat(gap), short), Style::default().fg(DIM)));
        }
        ListItem::new(Line::from(sp))
    }).collect();

    if items.is_empty() {
        let msg = if app.mode == Mode::Git && app.git.is_none() { "Not inside a git repository." }
            else if app.mode == Mode::Bookmarks { "No bookmarks pinned yet. Press 'b' in Navigate or Menu to pin a folder." }
            else if app.mode == Mode::PinnedCmds && app.query.is_empty() { "No pinned commands. Press Ctrl+G on a command in History or Run." }
            else if app.query.is_empty() { "Nothing here." } else { "No matches." };
        f.render_widget(Paragraph::new(msg).style(Style::default().fg(DIM)), list_area);
    } else {
        app.state.select(Some(app.sel));
        let list = List::new(items)
            .highlight_style(Style::default().bg(sel_bg(acc)).fg(acc).add_modifier(Modifier::BOLD))
            .highlight_symbol("❯ ");
        f.render_stateful_widget(list, list_area, &mut app.state);
    }
    if let Some(r) = input_area {
        let n = app.filtered.len();
        f.render_widget(Paragraph::new(Line::from(vec![
            Span::styled("/ ", Style::default().fg(acc).add_modifier(Modifier::BOLD)),
            Span::raw(app.query.clone()), Span::styled("▏", Style::default().fg(acc)),
            Span::styled(format!("   {n}"), Style::default().fg(DIM)),
        ])), r);
    }
}

fn footer(
    app: &App,
    acc: Color,
    width: u16,
    session_mode: SessionMode,
    panes: Panes,
) -> Line<'static> {
    let toggle_key = app.cfg.shell.toggle_key.as_str();
    if let Some(notice) = &app.notice {
        return Line::styled(
            format!(" {notice}"),
            Style::default().fg(Color::Rgb(240, 200, 90)),
        );
    }
    if !panes.hud {
        return Line::from(vec![
            Span::raw(" "),
            Span::styled(toggle_key.to_string(), Style::default().fg(acc).add_modifier(Modifier::BOLD)),
            Span::styled(" focus · ", Style::default().fg(DIM)),
            Span::styled("h", Style::default().fg(acc).add_modifier(Modifier::BOLD)),
            Span::styled(" Hide/show the HUD panel", Style::default().fg(DIM)),
        ]);
    }
    if session_mode == SessionMode::Shell {
        return Line::from(vec![
            Span::raw(" "),
            Span::styled(toggle_key.to_string(), Style::default().fg(acc).add_modifier(Modifier::BOLD)),
            Span::styled(" focus HUD · keys go to shell", Style::default().fg(DIM)),
        ]);
    }

    let extra_hint = if app.overlay.is_none() && !app.searching {
        format!("  {toggle_key} Switch · h Hide/show the HUD panel · S shell")
    } else {
        format!("  {toggle_key} Switch")
    };
    let available_width = width.saturating_sub(UnicodeWidthStr::width(extra_hint.as_str()) as u16);
    let mut line = hud_footer(app, acc, available_width);
    if app.overlay.is_none() && !app.searching {
        line.spans.push(Span::raw("  "));
        line.spans.push(Span::styled(toggle_key.to_string(), Style::default().fg(acc).add_modifier(Modifier::BOLD)));
        line.spans.push(Span::styled(" Switch · ", Style::default().fg(DIM)));
        line.spans.push(Span::styled("h", Style::default().fg(acc).add_modifier(Modifier::BOLD)));
        line.spans.push(Span::styled(" Hide/show the HUD panel · ", Style::default().fg(DIM)));
        line.spans.push(Span::styled("S", Style::default().fg(acc).add_modifier(Modifier::BOLD)));
        line.spans.push(Span::styled(if panes.shell { " Hide shell" } else { " Show shell" }, Style::default().fg(DIM)));
    } else {
        line.spans.push(Span::styled(extra_hint, Style::default().fg(DIM)));
    }
    line
}

fn copy_footer(app: &App) -> Line<'static> {
    if let Some(notice) = &app.notice {
        return Line::styled(
            format!(" {notice}"),
            Style::default().fg(Color::Rgb(240, 200, 90)),
        );
    }
    Line::from(vec![
        Span::styled(" COPY ", Style::default().fg(Color::Black).bg(accent(app)).add_modifier(Modifier::BOLD)),
        Span::styled(" ↑↓ select · v anchor · y copy · PgUp/PgDn scroll · Esc cancel", Style::default().fg(DIM)),
    ])
}

fn hud_footer(app: &App, acc: Color, width: u16) -> Line<'static> {
    let keys = footer_keys(&app.mode, app.searching, app.overlay.is_some());
    if app.overlay.is_none() && !app.searching && app.mode == Mode::Files {
        return file_footer(&keys, acc, width as usize);
    }
    fit_footer(&keys, acc, width as usize)
}

fn footer_keys(mode: &Mode, searching: bool, overlay: bool) -> Vec<(&'static str, &'static str)> {
    if overlay {
        return [("Enter", "Confirm"), ("E", "Edit"), ("Esc", "Cancel")].to_vec();
    }
    let mut keys = match mode {
        Mode::Menu => &[("↑↓", "Move"), ("Enter", "Open"), ("b", "Bookmark dir"), ("Esc", "Close")][..],
        Mode::Files => &[("b", "Bookmark"), (".", "Hidden"), ("Enter", "cd / open"), ("↑↓", "Move"), ("→", "Enter dir"), ("←", "Parent"), ("Q", "cd & quit"), ("Tab", "Actions"), ("/", "Search"), ("Esc", "Close")][..],
        Mode::Bookmarks => &[("↑↓", "Move"), ("Enter", "Jump / cd"), ("d / x", "Delete pin"), ("←", "Back"), ("Esc", "Close")][..],
        Mode::History => &[("type", "Search"), ("↑↓", "Move"), ("Ctrl+G", "Pin command"), ("Enter", "Run"), ("Tab", "Edit first"), ("←", "Back"), ("Esc", "Close")][..],
        Mode::Run => &[("↑↓", "Move"), ("Ctrl+G", "Pin command"), ("Enter", "Run"), ("Tab", "Edit first"), ("/", "Search"), ("Esc", "Close")][..],
        Mode::PinnedCmds => &[("↑↓", "Move"), ("d", "Description"), ("Ctrl+G", "Unpin"), ("Enter", "Run"), ("Tab", "Edit first"), ("/", "Search"), ("Esc", "Close")][..],
        Mode::Find => &[("type", "Search"), ("↑↓", "Move"), ("Enter", "cd / open"), ("Tab", "Actions"), ("←", "Back"), ("Esc", "Close")][..],
        Mode::GitFiles => &[("↑↓", "Move"), ("Space", "Stage/Unstage"), ("Enter", "Actions"), ("/", "Search"), ("←", "Back"), ("Esc", "Close")][..],
        Mode::Theme => &[("↑↓", "Move"), ("Enter", "Apply & Save"), ("←", "Back"), ("Esc", "Close")][..],
        Mode::Explain => &[("type", "Command name"), ("↑↓", "Move"), ("Enter", "Examples"), ("←", "Back"), ("Esc", "Close")][..],
        Mode::ExplainCmd(_) => &[("↑↓", "Move"), ("Enter", "Put in shell"), ("←", "Back"), ("Esc", "Close")][..],
        _ => &[("↑↓", "Move"), ("Enter", "Select"), ("Tab", "Edit first"), ("←", "Back"), ("/", "Search"), ("Esc", "Close")][..],
    }.to_vec();
    if !matches!(mode, Mode::Menu) {
        for key in &mut keys {
            if *key == ("Esc", "Close") {
                *key = ("Esc", "Back");
            }
        }
    }
    if !searching && !matches!(mode, Mode::Menu) {
        keys.insert(0, ("m", "Menu"));
    }
    keys
}

fn file_footer(keys: &[(&str, &str)], acc: Color, width: usize) -> Line<'static> {
    if footer_line(keys, acc, 3).width() > width {
        fit_footer(
            &[("m", "Menu"), ("b", "Bookmark"), (".", "Hidden"), ("Enter", "Open"), ("↑↓", "Move"), ("Esc", "Back")],
            acc,
            width,
        )
    } else {
        fit_footer(keys, acc, width)
    }
}

fn fit_footer(keys: &[(&str, &str)], acc: Color, width: usize) -> Line<'static> {
    let compact: Vec<(&str, &str)> = keys.iter().map(|(key, desc)| {
        let desc = match *desc {
            "Bookmark dir" | "Bookmark" => "Pin",
            "Stage/Unstage" => "Stage",
            "Delete pin" => "Delete",
            "Jump / cd" => "Jump",
            "Apply & Save" => "Apply",
            "cd & quit" => "cd/quit",
            "cd / open" => "cd/open",
            "Enter dir" => "Dir",
            "Edit first" => "Edit",
            "Actions" => "Act",
            "Search" => "Find",
            "Hidden" => "Dot",
            other => other,
        };
        (*key, desc)
    }).collect();
    for gap in (0..=3).rev() {
        let line = footer_line(keys, acc, gap);
        if line.width() <= width {
            return line;
        }
    }
    for gap in (0..=1).rev() {
        let line = footer_line(&compact, acc, gap);
        if line.width() <= width {
            return line;
        }
    }
    let key_only: Vec<(&str, &str)> = keys.iter().enumerate().map(|(i, (key, _))| {
        (*key, if i == keys.len() - 1 && *key == "Esc" { keys[i].1 } else { "" })
    }).collect();
    for gap in (0..=1).rev() {
        let line = footer_line(&key_only, acc, gap);
        if line.width() <= width {
            return line;
        }
    }
    footer_line(&key_only, acc, 0)
}

fn footer_line(keys: &[(&str, &str)], acc: Color, gap: usize) -> Line<'static> {
    let mut spans = vec![Span::raw(" ")];
    for (index, (key, desc)) in keys.iter().enumerate() {
        spans.push(Span::styled(key.to_string(), Style::default().fg(acc).add_modifier(Modifier::BOLD)));
        if !desc.is_empty() {
            spans.push(Span::styled(format!(" {desc}"), Style::default().fg(DIM)));
        }
        if index + 1 < keys.len() {
            spans.push(Span::raw(" ".repeat(gap)));
        }
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_image_as_halfblock_lines() {
        let path = std::env::temp_dir().join("tman-halfblock-test.png");
        let img = image::RgbaImage::from_fn(2, 2, |_, y| {
            if y == 0 { image::Rgba([255, 0, 0, 255]) } else { image::Rgba([0, 0, 255, 255]) }
        });
        img.save(&path).unwrap();
        assert!(crate::app::is_image(&path));
        let lines = render_image_halfblocks(&path, 2, 1);
        let _ = std::fs::remove_file(&path);
        assert!(!lines.is_empty());
        assert_eq!(lines[0].spans[0].content.as_ref(), "▀");
        assert_eq!(lines[0].spans[0].style.fg, Some(Color::Rgb(255, 0, 0)));
        assert_eq!(lines[0].spans[0].style.bg, Some(Color::Rgb(0, 0, 255)));
    }

    #[test]
    fn shell_rgb_colors_fall_back_to_xterm_256_palette() {
        assert_eq!(
            vt_color(vt100::Color::Rgb(255, 0, 0), false),
            Color::Indexed(196)
        );
        assert_eq!(
            vt_color(vt100::Color::Rgb(255, 0, 0), true),
            Color::Rgb(255, 0, 0)
        );
    }

    #[test]
    fn undersized_terminals_keep_the_virtual_shell_size_safe() {
        assert_eq!(shell_size(1, 1, Panes { hud: false, ..Panes::default() }), (5, 20));
    }


    #[test]
    fn shell_gets_the_primary_area_and_expands_when_hud_is_hidden() {
        let both = Panes::default();
        let wide = Rect::new(0, 0, 120, 40);
        let (wide_shell, wide_hud) = main_areas(wide, both);
        let (wide_shell, wide_hud) = (wide_shell.unwrap(), wide_hud.unwrap());
        assert!(wide_shell.width > wide_hud.width);
        assert_eq!(wide_shell.width + wide_hud.width, wide.width);

        let narrow = Rect::new(0, 0, 80, 40);
        let (narrow_shell, narrow_hud) = main_areas(narrow, both);
        let (narrow_shell, narrow_hud) = (narrow_shell.unwrap(), narrow_hud.unwrap());
        assert_eq!(narrow_shell.width, narrow_hud.width);
        assert!(narrow_shell.height > narrow_hud.height);

        assert_eq!(main_areas(wide, Panes { hud: false, ..both }), (Some(wide), None));
        assert_eq!(main_areas(wide, Panes { shell: false, ..both }), (None, Some(wide)));
    }

    #[test]
    fn dragging_the_divider_moves_the_split() {
        let body = Rect::new(0, 4, 200, 30);
        let panes = Panes::default();
        let (shell, hud) = main_areas(body, panes);
        let (shell, hud) = (shell.unwrap(), hud.unwrap());
        assert!(on_divider(body, panes, shell.right() - 1, 10));
        assert!(on_divider(body, panes, hud.x, 10));
        assert!(!on_divider(body, panes, 10, 10));
        assert!(!on_divider(body, Panes { shell: false, ..panes }, hud.x, 10));

        let moved = Panes { split: split_at(body, 99, 10), ..panes };
        assert_eq!(main_areas(body, moved).0.unwrap().right(), 100);
        assert_eq!(split_at(body, 0, 10), MIN_SPLIT);
        assert_eq!(split_at(body, 199, 10), MAX_SPLIT);
    }

    #[test]
    fn shell_button_sits_at_the_right_of_the_tab_bar() {
        assert!(on_shell_button(120, 40, true, 119, 3));
        assert!(!on_shell_button(120, 40, true, 50, 3));
        assert!(!on_shell_button(120, 40, true, 119, 4));
        let mut panes = Panes::default();
        let mut mode = SessionMode::Shell;
        let mut copy = None;
        toggle_shell(&mut panes, &mut mode, &mut copy);
        assert!(!panes.shell && panes.hud);
        assert_eq!(mode, SessionMode::Nav);
        toggle_shell(&mut panes, &mut mode, &mut copy);
        assert!(panes.shell);
    }

    #[test]
    fn footer_reports_the_active_focus_and_hud_visibility_keys() {
        let app = App::new(Config::default(), std::env::current_dir().unwrap());
        assert!(footer(&app, Color::White, 100, SessionMode::Nav, Panes::default())
            .to_string()
            .contains("Switch"));
        assert!(footer(&app, Color::White, 100, SessionMode::Nav, Panes::default())
            .to_string()
            .contains("Hide/show the HUD panel"));
        assert!(footer(&app, Color::White, 100, SessionMode::Shell, Panes::default())
            .to_string()
            .contains("keys go to shell"));
        assert!(footer(&app, Color::White, 100, SessionMode::Shell, Panes { hud: false, ..Panes::default() })
            .to_string()
            .contains("Hide/show the HUD panel"));
    }

    #[test]
    fn quitting_leaves_the_terminal_in_the_embedded_shells_folder() {
        let launch = std::env::current_dir().unwrap();
        let tmp = std::env::temp_dir();
        let expected = format!("x:cd -- {}", shell_quote(&tmp.to_string_lossy()));
        assert_eq!(cd_on_quit(true, &launch, Some(&tmp)), Some(expected));
        assert_eq!(cd_on_quit(false, &launch, Some(&tmp)), None, "respects cd_on_quit = false");
        assert_eq!(cd_on_quit(true, &launch, Some(&launch)), None, "no-op when nothing moved");
        assert_eq!(cd_on_quit(true, &launch, None), None, "no shell left (it exited)");
        assert_eq!(cd_on_quit(true, &launch, Some(Path::new("/definitely/missing"))), None);
    }

    #[test]
    fn mouse_hits_map_to_tabs_and_list_rows() {
        let shells = vec![
            ShellPane::with_shell_for_test(),
            ShellPane::with_shell_for_test(),
        ];
        // " 1 sh " is 6 columns wide, then " 2 sh ".
        assert_eq!(tab_at(&shells, 120, 40, 0, 3), Some(0));
        assert_eq!(tab_at(&shells, 120, 40, 5, 3), Some(0));
        assert_eq!(tab_at(&shells, 120, 40, 6, 3), Some(1));
        assert_eq!(tab_at(&shells, 120, 40, 12, 3), None);
        assert_eq!(tab_at(&shells, 120, 40, 0, 4), None, "only the tab bar row");
        assert_eq!(tab_at(&shells, 30, 40, 0, 3), None, "too small to draw tabs");

        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        let click = |column, row| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(list_row(&app, click(10, 10)), None, "nothing drawn yet");
        app.list_area = Some(Rect::new(80, 6, 30, 10));
        assert_eq!(list_row(&app, click(85, 6)), Some(0));
        assert_eq!(list_row(&app, click(85, 9)), Some(3));
        assert_eq!(list_row(&app, click(79, 9)), None);
        assert_eq!(list_row(&app, click(85, 16)), None);
    }

    #[test]
    fn poll_input_reports_a_hung_up_terminal_instead_of_spinning() {
        let (mut master, mut slave) = (0, 0);
        let opened = unsafe {
            // null_mut: macOS declares termp/winp as *mut, Linux as *const (which *mut coerces to).
            libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut())
        };
        assert_eq!(opened, 0);
        unsafe { libc::close(master) };
        let started = Instant::now();
        assert!(matches!(poll_input_fd(slave, Duration::from_millis(200)), Ok(None)));
        unsafe { libc::close(slave) };
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn quit_confirmation_names_the_key_to_press_again() {
        assert_eq!(key_label(KeyCode::Char('q')), "q");
        assert_eq!(key_label(KeyCode::Esc), "Esc");
    }

    #[test]
    fn persistent_sessions_accept_zsh_bash_and_fish() {
        assert!(is_supported_session_shell("zsh"));
        assert!(is_supported_session_shell("bash"));
        assert!(is_supported_session_shell("fish"));
        assert!(!is_supported_session_shell("csh"));
    }

    #[test]
    fn esc_and_ctrl_c_return_focus_to_the_shell_instead_of_quitting() {
        use crossterm::event::KeyEvent;
        assert!(is_focus_shell_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(is_focus_shell_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)));
        assert!(!is_focus_shell_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)));
        assert!(!is_focus_shell_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)));
    }

    #[test]
    fn run_child_returns_the_shell_exit_code() {
        let null = File::open("/dev/null").unwrap();
        assert_eq!(run_child(Path::new("/"), "exit 7", &null).unwrap(), 7);
    }

    #[test]
    fn dispatcher_runs_commands_without_exiting_tman() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        let cwd = app.cwd.clone();
        let mut ran = None;
        dispatch_action(&mut app, Action::Run("git status".into()), |run_cwd, command| {
            assert_eq!(run_cwd, cwd);
            ran = Some(command.to_string());
            Ok(())
        }).unwrap();
        assert_eq!(ran.as_deref(), Some("git status"));
        assert!(app.result.is_none());
        assert!(!app.quit);

        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        dispatch_action(&mut app, Action::Insert("git status".into()), |_, _| Ok(())).unwrap();
        assert_eq!(app.result.as_deref(), Some("i:git status"));
        assert!(app.quit);
    }

    #[test]
    fn dispatcher_turns_directory_change_into_existing_shell_protocol() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        let path = std::path::PathBuf::from("/tmp/tman path");
        dispatch_action(&mut app, Action::Cd(path), |_, _| Ok(())).unwrap();
        assert_eq!(app.result.as_deref(), Some("x:cd -- '/tmp/tman path'"));
        assert!(app.quit);
    }

    #[test]
    fn overlay_dispatcher_preserves_exit_and_run_protocol() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        dispatch_overlay_action(&mut app, Action::Run("git status".into()));
        assert_eq!(app.result.as_deref(), Some("x:git status"));
        assert!(app.quit);

        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        dispatch_overlay_action(&mut app, Action::Insert("git status".into()));
        assert_eq!(app.result.as_deref(), Some("i:git status"));
        assert!(app.quit);
    }

    #[test]
    fn footer_compacts_spacing_and_labels_to_fit() {
        let keys = [
            ("↑↓", "Move"), ("→", "Enter dir"), ("←", "Parent"), ("Enter", "cd / open"),
            ("Q", "cd & quit"), ("b", "Bookmark"), ("Tab", "Actions"), ("/", "Search"),
            (".", "Hidden"), ("Esc", "Close"),
        ];
        let fitted = fit_footer(&keys, Color::White, 80);
        assert!(fitted.width() <= 80);
        let text = fitted.to_string();
        assert!(text.contains("↑↓"));
        assert!(text.contains("cd/open"));
        assert!(text.contains("Pin"));
        assert!(text.contains("Esc"));
        assert!(text.contains("Close"));
    }

    #[test]
    fn footer_keeps_close_visible_on_narrow_terminal() {
        let keys = [("↑↓", "Move"), ("Enter", "Open"), ("b", "Bookmark dir"), ("Esc", "Close")];
        let fitted = fit_footer(&keys, Color::White, 40);
        assert!(fitted.width() <= 40);
        assert!(fitted.to_string().contains("Esc"));
        assert!(fitted.to_string().contains("Close"));
    }

    #[test]
    fn narrow_file_footer_prioritizes_menu_bookmark_hidden_enter_then_movement() {
        let keys = footer_keys(&Mode::Files, false, false);
        let footer = file_footer(&keys, Color::White, 80).to_string();
        let order = ["m", "b", ".", "Enter", "↑↓", "Esc"];
        let positions: Vec<usize> = order.iter().map(|key| footer.find(key).unwrap()).collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(footer.contains("Menu"));
        assert!(footer.contains("Bookmark") || footer.contains("Pin"));
        assert!(footer.contains("Hidden") || footer.contains("Dot"));
        assert!(footer.contains("Back"), "Esc goes back from submenus");
    }

    #[test]
    fn submenu_footer_shows_menu_shortcut_unless_searching_or_overlaid() {
        assert_eq!(footer_keys(&Mode::Files, false, false)[0], ("m", "Menu"));
        assert_ne!(footer_keys(&Mode::Files, true, false)[0], ("m", "Menu"));
        assert_eq!(footer_keys(&Mode::Files, false, true)[0], ("Enter", "Confirm"));
    }
}

fn draw_overlay(f: &mut Frame, ov: &Overlay, acc: Color, area: Rect) {
    if let Overlay::Description { command, text } = ov {
        let lines = vec![Line::raw(format!(" {command}")), Line::raw(""), Line::raw(format!(" {text}▏")), Line::raw(""), Line::raw(" Enter: save  ·  Esc: cancel")];
        let w = area.width.saturating_sub(4).min(72);
        let h = (lines.len() as u16 + 2).min(area.height);
        let r = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height.saturating_sub(h)) / 2, width: w, height: h };
        f.render_widget(Clear, r);
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(block("DESCRIPTION".into(), acc)), r);
        return;
    }
    let (title, color, cmd, reason) = match ov {
        Overlay::Danger(c, r) => ("WARNING: DESTRUCTIVE ACTION", Color::Rgb(240, 100, 100), c, Some(*r)),
        Overlay::Preview(c) => ("COMMAND PREVIEW", acc, c, None),
        Overlay::Description { .. } => unreachable!(),
    };
    let mut lines: Vec<Line> = vec![Line::raw("")];
    if let Some(r) = reason { lines.push(Line::raw(format!(" {r}"))); lines.push(Line::raw("")); lines.push(Line::styled(" Command:", Style::default().fg(DIM))); }
    for l in cmd.text.lines() { lines.push(Line::styled(format!("   {l}"), Style::default().add_modifier(Modifier::BOLD))); }
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(" [Enter] ", Style::default().fg(color).add_modifier(Modifier::BOLD)),
        Span::raw(if cmd.exec { "Execute   " } else { "Insert   " }),
        Span::styled("[E] ", Style::default().fg(color).add_modifier(Modifier::BOLD)), Span::raw("Edit   "),
        Span::styled("[Esc] ", Style::default().fg(color).add_modifier(Modifier::BOLD)), Span::raw("Cancel"),
    ]));
    let w = area.width.saturating_sub(4).min(72);
    let h = (lines.len() as u16 + 2).min(area.height);
    let r = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height.saturating_sub(h)) / 2, width: w, height: h };
    f.render_widget(Clear, r);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(block(title.to_string(), color)), r);
}
