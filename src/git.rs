use std::path::{Path, PathBuf};
use std::process::Command;

pub struct GitInfo {
    pub branch: String,
    pub staged: usize,
    pub modified: usize,
    pub untracked: usize,
    pub ahead: usize,
    pub behind: usize,
    pub root: PathBuf,
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
}

fn parse_head(head: &str) -> (String, usize, usize) {
    let head = head.trim_start_matches("## ");
    let branch = if let Some(b) = head.strip_prefix("No commits yet on ") {
        b.to_string()
    } else if head.starts_with("HEAD (no branch)") {
        "detached".into()
    } else {
        head.split("...").next().unwrap_or(head).split(' ').next().unwrap_or(head).to_string()
    };
    let (mut ahead, mut behind) = (0, 0);
    if let Some( bracket ) = head.split('[').nth(1).and_then(|s| s.strip_suffix(']')) {
        for part in bracket.split(',') {
            let p = part.trim();
            if let Some(n) = p.strip_prefix("ahead ").and_then(|v| v.parse().ok()) { ahead = n; }
            if let Some(n) = p.strip_prefix("behind ").and_then(|v| v.parse().ok()) { behind = n; }
        }
    }
    (branch, ahead, behind)
}

pub fn info(cwd: &Path) -> Option<GitInfo> {
    let root = PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"])?.trim());
    let st = git(cwd, &["status", "--porcelain=v1", "-b"])?;
    let mut lines = st.lines();
    let (branch, ahead, behind) = parse_head(lines.next().unwrap_or(""));
    let (mut staged, mut modified, mut untracked) = (0, 0, 0);
    for l in lines {
        let b = l.as_bytes();
        if b.len() < 2 {
            continue;
        }
        if &b[..2] == b"??" {
            untracked += 1;
        } else {
            if b[0] != b' ' {
                staged += 1;
            }
            if b[1] != b' ' {
                modified += 1;
            }
        }
    }
    Some(GitInfo { branch, staged, modified, untracked, ahead, behind, root })
}

/// Stages an unstaged/untracked file, or unstages a purely staged file.
pub fn toggle_stage(cwd: &Path, path: &Path, status: &str) {
    let p = path.to_string_lossy();
    let is_unstaged = status == "??" || status.ends_with('M') || status.ends_with('D') || status.len() == 1 && !status.starts_with('A');
    if status == "??" || status.chars().nth(1).map(|c| c != ' ').unwrap_or(false) {
        let _ = git(cwd, &["add", "--", &p]);
    } else if !is_unstaged || !status.is_empty() {
        let _ = git(cwd, &["restore", "--staged", "--", &p])
            .or_else(|| git(cwd, &["reset", "HEAD", "--", &p]));
    }
}

/// (status code, absolute path)
pub fn changed_files(cwd: &Path) -> Vec<(String, PathBuf)> {
    let Some(root) = git(cwd, &["rev-parse", "--show-toplevel"]) else { return vec![] };
    let root = PathBuf::from(root.trim());
    // -z: paths are raw (no C-style quoting of spaces, quotes or non-ASCII names).
    parse_status_z(&git(cwd, &["status", "--porcelain=v1", "-z"]).unwrap_or_default())
        .into_iter()
        .map(|(code, path)| (code, root.join(path)))
        .collect()
}

fn parse_status_z(out: &str) -> Vec<(String, String)> {
    let mut entries = out.split('\0');
    let mut v = vec![];
    while let Some(entry) = entries.next() {
        if entry.len() < 4 || !entry.is_char_boundary(3) {
            continue;
        }
        let code = &entry[..2];
        if code.contains('R') || code.contains('C') {
            entries.next(); // rename/copy: the original path follows as its own field
        }
        v.push((code.to_string(), entry[3..].to_string()));
    }
    v
}

pub fn diff_preview(cwd: &Path, path: &Path, max: usize) -> Vec<String> {
    let p = path.to_string_lossy();
    git(cwd, &["diff", "HEAD", "--", &p])
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.lines().take(max).map(String::from).collect())
        .unwrap_or_default()
}

pub struct Branch {
    /// What to show and to log: `main`, `origin/feature`.
    pub name: String,
    /// What to `git switch` to: remote branches drop their remote (`feature`), so git creates a
    /// local tracking branch whatever the remote is called.
    pub target: String,
    pub subject: String,
}

pub fn branches(cwd: &Path) -> Vec<Branch> {
    parse_branches(&git(cwd, &["for-each-ref", "--sort=-committerdate", "refs/heads", "refs/remotes", "--format=%(refname)|%(subject)"])
        .unwrap_or_default())
}

fn parse_branches(out: &str) -> Vec<Branch> {
    out.lines()
        .filter_map(|l| l.split_once('|'))
        .filter_map(|(refname, subject)| {
            let subject = subject.trim().to_string();
            if let Some(name) = refname.strip_prefix("refs/heads/") {
                return Some(Branch { name: name.into(), target: name.into(), subject });
            }
            let name = refname.strip_prefix("refs/remotes/")?;
            let (_remote, branch) = name.split_once('/')?;
            // refs/remotes/<remote>/HEAD is a pointer, not a branch (its short name is just "origin").
            (branch != "HEAD").then(|| Branch { name: name.into(), target: branch.into(), subject })
        })
        .take(50)
        .collect()
}

pub fn branch_log(cwd: &Path, branch: &str, max: usize) -> Vec<String> {
    git(cwd, &["log", "--oneline", "-n", &max.to_string(), branch])
        .map(|s| s.lines().map(String::from).collect())
        .unwrap_or_default()
}

/// (stash_ref, description)
pub fn stashes(cwd: &Path) -> Vec<(String, String)> {
    git(cwd, &["stash", "list"])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once(": ").map(|(r, d)| (r.trim().to_string(), d.trim().to_string())))
        .collect()
}

pub fn stash_preview(cwd: &Path, stash_ref: &str, max: usize) -> Vec<String> {
    git(cwd, &["stash", "show", "-p", stash_ref])
        .map(|s| s.lines().take(max).map(String::from).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn branches_skip_remote_head_and_switch_any_remote_by_branch_name() {
        let out = "refs/heads/main|init\nrefs/remotes/origin/HEAD|init\nrefs/remotes/origin/main|init\nrefs/remotes/fork/feat/x|wip\n";
        let b = parse_branches(out);
        let got: Vec<_> = b.iter().map(|b| (b.name.as_str(), b.target.as_str())).collect();
        assert_eq!(got, [("main", "main"), ("origin/main", "main"), ("fork/feat/x", "feat/x")]);
    }

    #[test]
    fn status_z_keeps_odd_paths_and_skips_rename_sources() {
        let out = " M caf\u{e9} menu.txt\0R  new name.rs\0old name.rs\0?? \"quoted\".md\0";
        assert_eq!(parse_status_z(out), [
            (" M".to_string(), "caf\u{e9} menu.txt".to_string()),
            ("R ".to_string(), "new name.rs".to_string()),
            ("??".to_string(), "\"quoted\".md".to_string()),
        ]);
    }

    #[test]
    fn parses_branch_and_ahead_behind() {
        assert_eq!(parse_head("## main...origin/main [ahead 2, behind 1]"), ("main".into(), 2, 1));
        assert_eq!(parse_head("## feat/ui...origin/feat/ui [ahead 3]"), ("feat/ui".into(), 3, 0));
        assert_eq!(parse_head("## HEAD (no branch)"), ("detached".into(), 0, 0));
    }
}
