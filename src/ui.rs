use crate::app::{App, Mode, Overlay};
use crate::config::Config;
use crate::fs::display_path;
use crossterm::event::{self, Event, KeyEventKind};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{cursor, execute};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use std::fs::OpenOptions;
use std::io;
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

/// Restores the terminal on every exit path: normal return, `?` error, panic unwind.
struct TermGuard;
impl Drop for TermGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        if let Ok(mut tty) = OpenOptions::new().write(true).open("/dev/tty") {
            let _ = execute!(tty, LeaveAlternateScreen, cursor::Show);
        }
    }
}

/// Draws on /dev/tty so stdout stays free to carry the result back to the shell widget.
pub fn run() -> io::Result<Option<String>> {
    let cfg = Config::load();
    let tty = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    let stop = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT, signal_hook::consts::SIGHUP] {
        let _ = signal_hook::flag::register(sig, Arc::clone(&stop));
    }
    enable_raw_mode()?;
    let _guard = TermGuard;
    let mut out = tty;
    execute!(out, EnterAlternateScreen, cursor::Hide)?;
    let mut term = Terminal::new(CrosstermBackend::new(out))?;
    let mut app = App::new(cfg, std::env::current_dir()?);
    loop {
        term.draw(|f| draw(f, &mut app))?;
        if app.quit || stop.load(Ordering::Relaxed) { break; }
        let wait = if app.animating() { Duration::from_millis(16) } else { Duration::from_millis(250) };
        if event::poll(wait)? {
            if let Event::Key(k) = event::read()? {
                if k.kind == KeyEventKind::Press { app.on_key(k); }
            }
        }
        if std::mem::take(&mut app.shell_requested) {
            run_shell(&app.cwd)?;
            app.refresh();
            term.clear()?;
        }
    }
    Ok(app.result.take())
}

fn run_shell(cwd: &Path) -> io::Result<()> {
    let mut tty = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    let fd = tty.as_raw_fd();
    let original_group = unsafe { libc::tcgetpgrp(fd) };
    if original_group == -1 {
        return Err(io::Error::last_os_error());
    }

    let shell = std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/sh".into());
    let stdin = tty.try_clone()?;
    let stdout = tty.try_clone()?;
    let stderr = tty.try_clone()?;
    let mut command = Command::new(shell);
    command
        .arg("-i")
        .current_dir(cwd)
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .process_group(0);

    disable_raw_mode()?;
    execute!(tty, LeaveAlternateScreen, cursor::Show)?;

    let shell_result = (|| {
        let mut child = command.spawn()?;
        let child_group = child.id() as libc::pid_t;
        if let Err(error) = set_foreground_group(fd, child_group) {
            let cleanup_error = stop_shell_child(&mut child, fd, original_group);
            return Err(combine_errors(error, cleanup_error));
        }
        let continue_result = unsafe { libc::kill(child_group, libc::SIGCONT) };
        if continue_result == -1 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                let cleanup_error = stop_shell_child(&mut child, fd, original_group);
                return Err(combine_errors(error, cleanup_error));
            }
        }

        let wait_result = child.wait();
        let foreground_result = set_foreground_group(fd, original_group);
        foreground_result?;
        wait_result?;
        Ok(())
    })();

    let raw_mode_result = enable_raw_mode();
    let screen_result = execute!(tty, EnterAlternateScreen, cursor::Hide);
    raw_mode_result?;
    screen_result?;
    shell_result
}

fn stop_shell_child(child: &mut Child, fd: RawFd, original_group: libc::pid_t) -> Option<io::Error> {
    let kill_error = child.kill().err().filter(|e| e.kind() != io::ErrorKind::InvalidInput);
    let wait_error = child.wait().err();
    let foreground_error = set_foreground_group(fd, original_group).err();
    kill_error.or(wait_error).or(foreground_error)
}

fn combine_errors(error: io::Error, cleanup_error: Option<io::Error>) -> io::Error {
    match cleanup_error {
        Some(cleanup_error) => io::Error::new(
            error.kind(),
            format!("{error}; shell cleanup also failed: {cleanup_error}"),
        ),
        None => error,
    }
}

fn set_foreground_group(fd: RawFd, group: libc::pid_t) -> io::Result<()> {
    let previous_handler = unsafe { libc::signal(libc::SIGTTOU, libc::SIG_IGN) };
    if previous_handler == libc::SIG_ERR {
        return Err(io::Error::last_os_error());
    }

    let set_result = unsafe { libc::tcsetpgrp(fd, group) };
    let set_error = if set_result == -1 {
        Some(io::Error::last_os_error())
    } else {
        None
    };
    let restore_result = unsafe { libc::signal(libc::SIGTTOU, previous_handler) };
    if restore_result == libc::SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    if let Some(error) = set_error {
        return Err(error);
    }
    Ok(())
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

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.size();
    let acc = accent(app);
    if area.width < 40 || area.height < 10 {
        f.render_widget(Paragraph::new("terminal too small").style(Style::default().fg(DIM)), area);
        return;
    }
    let rows = Layout::default().direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(3), Constraint::Length(1)]).split(area);

    // header: where am I
    let mut h = vec![Span::styled(display_path(&app.cwd), Style::default().add_modifier(Modifier::BOLD))];
    if let Some(g) = &app.git {
        h.push(Span::styled(format!("   ⎇ {}", g.branch), Style::default().fg(Color::Rgb(80, 220, 150))));
        if g.ahead > 0 || g.behind > 0 {
            h.push(Span::styled(format!(" ↑{} ↓{}", g.ahead, g.behind), Style::default().fg(acc)));
        }
        h.push(Span::styled(format!("  +{} ~{} ?{}", g.staged, g.modified, g.untracked), Style::default().fg(DIM)));
    }
    f.render_widget(Paragraph::new(Line::from(h)).block(block("tman".into(), acc)), rows[0]);

    // body: list + sliding context panel
    let eased = { let t = app.anim(); 1.0 - (1.0 - t).powi(3) };
    let right_pct = if app.cfg.ui.preview && area.width >= 70 { (eased * 45.0) as u16 } else { 0 };
    let cols = Layout::default().direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(100 - right_pct), Constraint::Percentage(right_pct)]).split(rows[1]);
    draw_list(f, app, cols[0], acc);
    if right_pct > 8 {
        let title = if app.mode == Mode::Menu { "MISSION CONTROL".to_string() } else { format!("PREVIEW  {}", app.preview.title.chars().take(40).collect::<String>()) };
        let lines: Vec<Line> = app.preview.lines.iter().map(|l| style_preview_line(l, acc)).collect();
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(block(title, DIM)), cols[1]);
    }

    f.render_widget(Paragraph::new(footer(app, acc, rows[2].width)), rows[2]);
    if let Some(ov) = &app.overlay { draw_overlay(f, ov, acc, area); }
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

fn draw_list(f: &mut Frame, app: &mut App, area: Rect, acc: Color) {
    let title = match &app.mode { Mode::Menu => "ACTIONS".to_string(), m => m.title().to_string() };
    let b = block(title, acc);
    let inner = b.inner(area);
    f.render_widget(b, area);
    let (list_area, input_area) = if app.searching {
        let s = Layout::default().direction(Direction::Vertical).constraints([Constraint::Min(1), Constraint::Length(1)]).split(inner);
        (s[0], Some(s[1]))
    } else { (inner, None) };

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

fn footer(app: &App, acc: Color, width: u16) -> Line<'static> {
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
        Mode::Menu => &[("F2", "Shell"), ("↑↓", "Move"), ("Enter", "Open"), ("b", "Bookmark dir"), ("Esc", "Close")][..],
        Mode::Files => &[("b", "Bookmark"), (".", "Hidden"), ("Enter", "cd / open"), ("↑↓", "Move"), ("→", "Enter dir"), ("←", "Parent"), ("Q", "cd & quit"), ("Tab", "Actions"), ("/", "Search"), ("Esc", "Close")][..],
        Mode::Bookmarks => &[("↑↓", "Move"), ("Enter", "Jump / cd"), ("d / x", "Delete pin"), ("←", "Back"), ("Esc", "Close")][..],
        Mode::History => &[("type", "Search"), ("↑↓", "Move"), ("Enter", "Run"), ("Tab", "Edit first"), ("←", "Back"), ("Esc", "Close")][..],
        Mode::Find => &[("type", "Search"), ("↑↓", "Move"), ("Enter", "cd / open"), ("Tab", "Actions"), ("←", "Back"), ("Esc", "Close")][..],
        Mode::GitFiles => &[("↑↓", "Move"), ("Space", "Stage/Unstage"), ("Enter", "Actions"), ("/", "Search"), ("←", "Back"), ("Esc", "Close")][..],
        Mode::Theme => &[("↑↓", "Move"), ("Enter", "Apply & Save"), ("←", "Back"), ("Esc", "Close")][..],
        _ => &[("↑↓", "Move"), ("Enter", "Select"), ("Tab", "Edit first"), ("←", "Back"), ("/", "Search"), ("Esc", "Close")][..],
    }.to_vec();
    if !matches!(mode, Mode::Menu) {
        if searching {
            keys.insert(0, ("F2", "Shell"));
        } else {
            keys.insert(0, ("m", "Menu"));
            keys.insert(1, ("F2", "Shell"));
        }
    }
    keys
}

fn file_footer(keys: &[(&str, &str)], acc: Color, width: usize) -> Line<'static> {
    if footer_line(keys, acc, 3).width() > width {
        fit_footer(
            &[("m", "Menu"), ("b", "Bookmark"), (".", "Hidden"), ("Enter", "Open"), ("↑↓", "Move"), ("F2", "Shell"), ("Esc", "Close")],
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
        (*key, if i == keys.len() - 1 && *key == "Esc" { "Close" } else { "" })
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
        let order = ["m", "b", ".", "Enter", "↑↓", "F2", "Esc"];
        let positions: Vec<usize> = order.iter().map(|key| footer.find(key).unwrap()).collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(footer.contains("Menu"));
        assert!(footer.contains("Bookmark") || footer.contains("Pin"));
        assert!(footer.contains("Hidden") || footer.contains("Dot"));
        assert!(footer.contains("Shell"));
        assert!(footer.contains("Close"));
    }

    #[test]
    fn submenu_footer_shows_menu_shortcut_unless_searching_or_overlaid() {
        assert_eq!(footer_keys(&Mode::Files, false, false)[0], ("m", "Menu"));
        assert_ne!(footer_keys(&Mode::Files, true, false)[0], ("m", "Menu"));
        assert_eq!(footer_keys(&Mode::Files, true, false)[0], ("F2", "Shell"));
        assert_eq!(footer_keys(&Mode::Files, false, true)[0], ("Enter", "Confirm"));
    }
}

fn draw_overlay(f: &mut Frame, ov: &Overlay, acc: Color, area: Rect) {
    let (title, color, cmd, reason) = match ov {
        Overlay::Danger(c, r) => ("WARNING: DESTRUCTIVE ACTION", Color::Rgb(240, 100, 100), c, Some(*r)),
        Overlay::Preview(c) => ("COMMAND PREVIEW", acc, c, None),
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
