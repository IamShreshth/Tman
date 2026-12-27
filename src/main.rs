mod app;
mod config;
mod explain;
mod fs;
mod fuzzy;
mod git;
mod history;
mod init;
mod key;
mod pins;
mod run;
mod safety;
mod shell;
mod sys;
mod ui;

use std::process::exit;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if matches!(std::env::var("TMAN_SESSION").as_deref(), Ok("1"))
        && is_session_launch(a.first().map(String::as_str))
    {
        eprintln!("tman: refusing to start a nested session");
        exit(1);
    }
    match a.first().map(String::as_str) {
        Some("-h") | Some("--help") | Some("help") => {
            println!("tman {} - Context-aware interactive layer over your terminal", env!("CARGO_PKG_VERSION"));
            println!("\nUsage:\n  tman [command]\n\nCommands:\n  ui                     Launch persistent shell session (default)\n  --overlay              Launch the legacy exit-and-run HUD\n  init <zsh|bash|fish>   Output shell integration script\n  config-path            Print configuration file path\n  default-config         Output default TOML configuration\n\nOptions:\n  -h, --help             Print help information\n  -V, --version          Print version information");
        }
        Some("-V") | Some("--version") | Some("version") => {
            println!("tman {}", env!("CARGO_PKG_VERSION"));
        }
        Some("init") => match a.get(1).and_then(|s| init::script(s)) {
            Some(t) => print!("{t}"),
            None => { eprintln!("usage: tman init <zsh|bash|fish>"); exit(2) }
        },
        Some("config-path") => println!("{}", config::path().display()),
        Some("default-config") => print!("{}", config::DEFAULT_TOML),
        Some("--overlay") => match ui::run_overlay() {
            Ok(Some(out)) => println!("{out}"),
            Ok(None) => {}
            Err(e) => { eprintln!("tman: {e}"); exit(1) }
        },
        Some("ui") | None => match ui::run() {
            Ok(Some(out)) => println!("{out}"),
            Ok(None) => {}
            Err(e) => { eprintln!("tman: {e}"); exit(1) }
        },
        Some(cmd) => {
            eprintln!("unknown command or flag: {cmd}\nusage: tman [ui | --overlay | init <shell> | config-path | default-config | --help | --version]");
            exit(2);
        }
    }
}

fn is_session_launch(command: Option<&str>) -> bool {
    matches!(command, None | Some("ui") | Some("--overlay"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_commands_that_launch_a_session() {
        assert!(is_session_launch(None));
        assert!(is_session_launch(Some("ui")));
        assert!(is_session_launch(Some("--overlay")));
        assert!(!is_session_launch(Some("init")));
        assert!(!is_session_launch(Some("--help")));
    }
}
