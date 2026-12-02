use std::collections::HashSet;
use std::{env, fs};

/// Loads the user's *real* shell history, most recent first, deduplicated.
/// Prefers TMAN_HISTORY_FILE (written by the shell widget from the live session),
/// then $HISTFILE, then ~/.zsh_history / ~/.bash_history.
pub fn load() -> Vec<String> {
    let home = env::var("HOME").unwrap_or_default();
    let shell = env::var("SHELL").unwrap_or_default();
    let shell = shell.rsplit('/').next().unwrap_or("");
    let fish = format!("{home}/.local/share/fish/fish_history");
    // The user's own shell first: a bash user may still have an old ~/.zsh_history lying around.
    let defaults = match shell {
        "fish" => [fish.clone(), format!("{home}/.bash_history"), format!("{home}/.zsh_history")],
        "bash" => [format!("{home}/.bash_history"), format!("{home}/.zsh_history"), fish.clone()],
        _ => [format!("{home}/.zsh_history"), format!("{home}/.bash_history"), fish.clone()],
    };
    let candidates = [env::var("TMAN_HISTORY_FILE").ok(), env::var("HISTFILE").ok()]
        .into_iter()
        .flatten()
        .chain(defaults);
    let Some((path, bytes)) = candidates
        .into_iter()
        .find_map(|p| fs::read(&p).ok().filter(|b| !b.is_empty()).map(|b| (p, b)))
    else {
        return vec![];
    };
    let text = String::from_utf8_lossy(&bytes);
    let is_fish = path.ends_with("fish_history");
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in text.lines().rev() {
        let cmd = if is_fish { parse_fish_line(line) } else { parse_line(line) };
        if !cmd.is_empty() && seen.insert(cmd.to_string()) {
            out.push(cmd.to_string());
            if out.len() >= 20_000 {
                break;
            }
        }
    }
    out
}

/// fish stores YAML-ish records: `- cmd: git status` followed by `  when: 1700000000`.
fn parse_fish_line(line: &str) -> &str {
    line.strip_prefix("- cmd: ").map(str::trim).unwrap_or("")
}

fn parse_line(line: &str) -> &str {
    let trimmed = line.trim();
    // zsh extended format: ": 1700000000:0;command"
    if trimmed.starts_with(": ") {
        if let Some((_, c)) = trimmed.split_once(';') {
            return c.trim();
        }
    }
    // bash timestamp format with HISTTIMEFORMAT: "#1700000000"
    if trimmed.starts_with('#') {
        let rest = &trimmed[1..];
        if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
            return "";
        }
    }
    trimmed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zsh_extended() {
        assert_eq!(parse_line(": 1700000000:0;git status"), "git status");
        assert_eq!(parse_line("  ls -la"), "ls -la");
    }

    #[test]
    fn fish_history_records() {
        assert_eq!(parse_fish_line("- cmd: git status"), "git status");
        assert_eq!(parse_fish_line("  when: 1700000000"), "");
        assert_eq!(parse_fish_line("  paths:"), "");
    }

    #[test]
    fn bash_timestamps() {
        assert_eq!(parse_line("#1700000000"), "");
        assert_eq!(parse_line("  #1680000000  "), "");
        assert_eq!(parse_line("# regular comment"), "# regular comment");
        assert_eq!(parse_line("cargo test #1"), "cargo test #1");
    }
}
