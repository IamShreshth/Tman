//! Plain-English command help: what a command is for and how people actually use it, instead of
//! the formal language of man pages. Built-in pages cover everyday commands; anything else falls
//! back to `tldr` (if installed) or the one-line `whatis` summary.
//!
//! Examples use concrete names (`notes.txt`, not `<file>`) because they are inserted into the shell
//! for editing, and `<...>` placeholders would turn into redirections if run unedited.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub struct Page {
    pub name: &'static str,
    /// What the command is for, in everyday words.
    pub summary: &'static str,
    /// (what it does, command)
    pub examples: &'static [(&'static str, &'static str)],
}

macro_rules! page {
    ($name:literal, $summary:literal, [$(($what:literal, $cmd:literal)),* $(,)?]) => {
        Page { name: $name, summary: $summary, examples: &[$(($what, $cmd)),*] }
    };
}

pub static PAGES: &[Page] = &[
    // ---- moving around & looking at files ----
    page!("ls", "Shows what is inside a folder.", [
        ("Everything here, with sizes and dates", "ls -lh"),
        ("Include hidden files (names starting with a dot)", "ls -la"),
        ("Newest files first", "ls -lt"),
        ("Biggest files first", "ls -lhS"),
    ]),
    page!("cd", "Moves you into another folder.", [
        ("Go into a folder", "cd projects"),
        ("Go up one level", "cd .."),
        ("Go to your home folder", "cd"),
        ("Jump back to the previous folder", "cd -"),
    ]),
    page!("pwd", "Prints the full path of the folder you are in right now.", [
        ("Where am I?", "pwd"),
    ]),
    page!("cat", "Prints a whole file to the screen. Best for short files.", [
        ("Show a file", "cat notes.txt"),
        ("Show with line numbers", "cat -n notes.txt"),
        ("Join two files into a new one", "cat part1.txt part2.txt > all.txt"),
    ]),
    page!("less", "Opens a long file so you can scroll through it. Press q to quit, / to search.", [
        ("Read a long file", "less server.log"),
        ("Scroll through another command's output", "ps aux | less"),
    ]),
    page!("head", "Shows the first few lines of a file.", [
        ("First 10 lines", "head notes.txt"),
        ("First 50 lines", "head -n 50 notes.txt"),
    ]),
    page!("tail", "Shows the last few lines of a file, or keeps watching it as it grows.", [
        ("Last 10 lines", "tail notes.txt"),
        ("Watch a log file live (Ctrl+C to stop)", "tail -f server.log"),
        ("Last 100 lines", "tail -n 100 server.log"),
    ]),
    page!("touch", "Creates an empty file, or updates the date on an existing one.", [
        ("Make a new empty file", "touch notes.txt"),
    ]),
    page!("mkdir", "Makes a new folder.", [
        ("New folder", "mkdir photos"),
        ("Make nested folders in one go", "mkdir -p projects/app/src"),
    ]),
    page!("cp", "Copies files or folders. The original stays where it is.", [
        ("Copy a file", "cp notes.txt notes-backup.txt"),
        ("Copy a whole folder", "cp -r photos photos-backup"),
        ("Copy but ask before overwriting", "cp -i notes.txt backup/"),
    ]),
    page!("mv", "Moves a file somewhere else, or renames it.", [
        ("Rename a file", "mv old-name.txt new-name.txt"),
        ("Move a file into a folder", "mv notes.txt documents/"),
        ("Ask before overwriting", "mv -i notes.txt documents/"),
    ]),
    page!("rm", "Deletes files for good. There is no trash/recycle bin, so double-check first.", [
        ("Delete a file", "rm notes.txt"),
        ("Ask before each delete", "rm -i *.log"),
        ("Delete a folder and everything in it (careful!)", "rm -r old-project"),
    ]),
    page!("ln", "Makes a shortcut (link) that points to another file or folder.", [
        ("Shortcut called 'latest' pointing to a folder", "ln -s releases/v2.1 latest"),
    ]),
    page!("find", "Searches for files by name, size, age and more, inside a folder and all its subfolders.", [
        ("Find files by name", "find . -name '*.pdf'"),
        ("Name search, ignoring upper/lower case", "find . -iname '*report*'"),
        ("Files bigger than 100 MB", "find . -type f -size +100M"),
        ("Files changed in the last day", "find . -type f -mtime -1"),
    ]),
    page!("grep", "Searches for text inside files and prints the matching lines.", [
        ("Find a word in a file", "grep 'error' server.log"),
        ("Search every file in this folder and below", "grep -rn 'TODO' ."),
        ("Ignore upper/lower case", "grep -i 'warning' server.log"),
        ("Show lines that do NOT match", "grep -v 'debug' server.log"),
        ("Filter another command's output", "ps aux | grep python"),
    ]),
    page!("wc", "Counts lines, words and characters.", [
        ("How many lines in a file", "wc -l notes.txt"),
        ("How many files are here", "ls | wc -l"),
    ]),
    page!("sort", "Puts lines in order.", [
        ("Alphabetical", "sort names.txt"),
        ("Numbers, biggest first", "sort -nr scores.txt"),
        ("Remove duplicate lines while sorting", "sort -u names.txt"),
    ]),
    page!("uniq", "Removes repeated lines that sit next to each other (sort first).", [
        ("Count how often each line appears", "sort access.log | uniq -c | sort -nr"),
    ]),
    page!("diff", "Shows what is different between two files.", [
        ("Compare two files", "diff old.txt new.txt"),
        ("Easier-to-read format", "diff -u old.txt new.txt"),
    ]),
    page!("sed", "Find-and-replace for text, usually on files or command output.", [
        ("Replace text and print the result (file unchanged)", "sed 's/old/new/g' notes.txt"),
        ("Replace text inside the file itself", "sed -i 's/old/new/g' notes.txt"),
    ]),
    page!("awk", "Picks out columns from text, like a tiny spreadsheet tool.", [
        ("Print the first column", "awk '{print $1}' data.txt"),
        ("Print 2nd column of a comma-separated file", "awk -F, '{print $2}' data.csv"),
    ]),
    page!("xargs", "Takes a list from another command and runs a command on each item.", [
        ("Delete every file that find lists", "find . -name '*.tmp' | xargs rm"),
    ]),
    page!("echo", "Prints text. Handy for checking variables.", [
        ("Print text", "echo 'hello'"),
        ("See what a variable holds", "echo $PATH"),
        ("Write text into a file (replaces it)", "echo 'hello' > notes.txt"),
        ("Add a line to the end of a file", "echo 'hello' >> notes.txt"),
    ]),
    // ---- permissions & admin ----
    page!("chmod", "Changes who is allowed to read, change or run a file.", [
        ("Make a script runnable", "chmod +x script.sh"),
        ("Only you can read/write it (e.g. keys)", "chmod 600 secret.key"),
        ("Everyone can read, only you can change", "chmod 644 notes.txt"),
    ]),
    page!("chown", "Changes which user owns a file. Usually needs sudo.", [
        ("Give a file back to yourself", "sudo chown $USER notes.txt"),
        ("A whole folder, everything inside", "sudo chown -R $USER project"),
    ]),
    page!("sudo", "Runs one command as the administrator (root). It asks for your password.", [
        ("Run a command as admin", "sudo dnf update"),
        ("Re-run your last command as admin", "sudo !!"),
    ]),
    page!("which", "Tells you where a command's program lives, and whether it is installed.", [
        ("Where is python?", "which python3"),
    ]),
    page!("man", "Opens the full official manual for a command. Press q to quit, / to search.", [
        ("Manual for ls", "man ls"),
        ("Search manuals by keyword", "man -k copy"),
    ]),
    page!("history", "Lists commands you typed before.", [
        ("Show recent commands", "history"),
        ("Find an old command", "history | grep ssh"),
    ]),
    page!("alias", "Makes a short nickname for a longer command (for this session; add it to ~/.bashrc to keep it).", [
        ("Make 'll' mean 'ls -lh'", "alias ll='ls -lh'"),
        ("List your aliases", "alias"),
    ]),
    page!("export", "Sets a variable that programs you start can see.", [
        ("Set a variable", "export API_URL=http://localhost:8080"),
        ("Add a folder to the places commands are looked up", "export PATH=\"$HOME/bin:$PATH\""),
    ]),
    page!("source", "Re-reads a settings file into your current shell, e.g. after editing ~/.bashrc.", [
        ("Reload bash settings", "source ~/.bashrc"),
        ("Turn on a Python virtual environment", "source .venv/bin/activate"),
    ]),
    // ---- processes & system ----
    page!("ps", "Lists programs that are running right now.", [
        ("Every running program", "ps aux"),
        ("Find a specific program", "ps aux | grep node"),
    ]),
    page!("top", "Live view of what is using your CPU and memory. Press q to quit.", [
        ("Open it", "top"),
    ]),
    page!("htop", "A friendlier, colourful version of top. Press F10 or q to quit.", [
        ("Open it", "htop"),
    ]),
    page!("kill", "Stops a running program by its ID number (PID, shown by ps or top).", [
        ("Ask a program to stop nicely", "kill 12345"),
        ("Force it to stop right now", "kill -9 12345"),
    ]),
    page!("pkill", "Stops running programs by name instead of by number.", [
        ("Stop every program called node", "pkill node"),
        ("Force stop", "pkill -9 node"),
    ]),
    page!("df", "Shows how much space is free on each disk.", [
        ("Free space, human-readable sizes", "df -h"),
    ]),
    page!("du", "Shows how much space files and folders take up.", [
        ("Size of each item here", "du -sh *"),
        ("Biggest items first", "du -sh * | sort -hr | head"),
    ]),
    page!("free", "Shows how much memory (RAM) is used and free.", [
        ("Memory, human-readable", "free -h"),
    ]),
    page!("systemctl", "Starts, stops and checks background services (like a database or web server).", [
        ("Is a service running?", "systemctl status sshd"),
        ("Start / stop / restart", "sudo systemctl restart nginx"),
        ("Start automatically at boot", "sudo systemctl enable --now docker"),
    ]),
    page!("journalctl", "Reads system and service logs.", [
        ("Logs for one service", "journalctl -u nginx"),
        ("Watch logs live", "journalctl -f"),
        ("Errors since last boot", "journalctl -b -p err"),
    ]),
    page!("dnf", "Fedora's app store for the terminal: install, update and remove software.", [
        ("Install something", "sudo dnf install htop"),
        ("Update everything", "sudo dnf upgrade"),
        ("Search for a package", "dnf search clipboard"),
        ("Remove something", "sudo dnf remove htop"),
    ]),
    page!("apt", "Ubuntu/Debian's app store for the terminal: install, update and remove software.", [
        ("Install something", "sudo apt install htop"),
        ("Update everything", "sudo apt update && sudo apt upgrade"),
        ("Search for a package", "apt search clipboard"),
    ]),
    // ---- archives ----
    page!("tar", "Packs many files into one archive file (.tar, .tar.gz) or unpacks one.", [
        ("Unpack a .tar.gz", "tar -xzf archive.tar.gz"),
        ("Pack a folder into a .tar.gz", "tar -czf backup.tar.gz project"),
        ("Peek inside without unpacking", "tar -tzf archive.tar.gz"),
    ]),
    page!("zip", "Packs files into a .zip archive.", [
        ("Zip a folder", "zip -r project.zip project"),
    ]),
    page!("unzip", "Unpacks a .zip archive.", [
        ("Unzip here", "unzip project.zip"),
        ("Unzip into a folder", "unzip project.zip -d project"),
    ]),
    // ---- network ----
    page!("ping", "Checks if another computer or website is reachable. Ctrl+C to stop.", [
        ("Is the internet working?", "ping -c 4 google.com"),
    ]),
    page!("curl", "Downloads things from the web or talks to web APIs.", [
        ("Print a web page / API response", "curl https://example.com"),
        ("Download to a file", "curl -LO https://example.com/file.zip"),
        ("Send JSON to an API", "curl -X POST -H 'Content-Type: application/json' -d '{\"name\":\"a\"}' https://example.com/api"),
    ]),
    page!("wget", "Downloads files from the web.", [
        ("Download a file", "wget https://example.com/file.zip"),
        ("Resume a broken download", "wget -c https://example.com/file.zip"),
    ]),
    page!("ssh", "Logs you into another computer over the network, securely.", [
        ("Log in to a server", "ssh user@192.168.1.10"),
        ("Use a different port", "ssh -p 2222 user@example.com"),
        ("Make a login key (do once)", "ssh-keygen -t ed25519"),
    ]),
    page!("scp", "Copies files to or from another computer over ssh.", [
        ("Upload a file", "scp notes.txt user@example.com:~/"),
        ("Download a file", "scp user@example.com:~/notes.txt ."),
    ]),
    page!("rsync", "Copies/syncs folders efficiently, only sending what changed. Great for backups.", [
        ("Sync a folder to a backup drive", "rsync -av project/ /mnt/backup/project/"),
        ("Sync to a server", "rsync -av project/ user@example.com:~/project/"),
    ]),
    page!("ip", "Shows your network setup, like your IP address.", [
        ("My IP addresses", "ip -brief address"),
    ]),
    page!("ss", "Shows which programs are listening on which network ports.", [
        ("What is listening on which port", "ss -tulpn"),
    ]),
    // ---- dev ----
    page!("git", "Keeps the history of your project's files so you can save versions, undo, and share code.", [
        ("What changed?", "git status"),
        ("Save a version (commit) of everything", "git add -A && git commit -m 'describe the change'"),
        ("Get the latest from the server", "git pull"),
        ("Send your commits to the server", "git push"),
        ("Make and switch to a new branch", "git switch -c my-feature"),
        ("Recent history, one line each", "git log --oneline -n 20"),
    ]),
    page!("crontab", "Schedules commands to run automatically at set times.", [
        ("Edit your schedule", "crontab -e"),
        ("See your schedule", "crontab -l"),
    ]),
    page!("nano", "A simple text editor that runs in the terminal. Ctrl+O saves, Ctrl+X quits.", [
        ("Edit a file", "nano notes.txt"),
    ]),
    page!("vim", "A powerful terminal text editor. Press i to type, Esc then :wq to save and quit, :q! to quit without saving.", [
        ("Edit a file", "vim notes.txt"),
    ]),
];

pub fn lookup(name: &str) -> Option<&'static Page> {
    let name = name.trim();
    PAGES.iter().find(|page| page.name == name)
}

/// The command a query is about: `"git push"` -> `"git"`, `"  tar -xzf"` -> `"tar"`.
pub fn command_name(query: &str) -> &str {
    query.split_whitespace().next().unwrap_or("")
}

/// Only plain command names are looked up externally, so a query can never inject shell syntax.
pub fn is_lookup_safe(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.+".contains(c))
        && !name.starts_with('-')
}

/// Help for a command tman has no built-in page for: `tldr` (short, example-first) when installed,
/// otherwise the one-line `whatis` summary. Bounded by a timeout so a slow `tldr` (e.g. updating its
/// cache over the network) can't freeze the HUD.
pub fn external(name: &str) -> Vec<String> {
    if !is_lookup_safe(name) {
        return vec![];
    }
    if let Some(text) = run_with_timeout("tldr", &[name], Duration::from_millis(1500)) {
        let lines: Vec<String> = text.lines().map(|line| strip_ansi(line).trim_end().to_string()).collect();
        if lines.iter().any(|line| !line.trim().is_empty()) {
            return lines;
        }
    }
    if let Some(text) = run_with_timeout("whatis", &[name], Duration::from_millis(800)) {
        return text
            .lines()
            .filter_map(|line| line.split_once(" - ").map(|(_, desc)| format!("{name}: {}", desc.trim())))
            .collect();
    }
    vec![]
}

fn run_with_timeout(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let text = reader.join().ok()?;
                return status.success().then_some(text);
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn built_in_pages_are_unique_and_complete() {
        let mut seen = HashSet::new();
        for page in PAGES {
            assert!(seen.insert(page.name), "duplicate page {}", page.name);
            assert!(!page.summary.is_empty() && !page.examples.is_empty(), "{} is empty", page.name);
        }
        assert!(lookup("tar").is_some());
        assert!(lookup(" git ").is_some());
        assert!(lookup("definitely-not-a-command").is_none());
    }

    #[test]
    fn examples_never_use_angle_bracket_placeholders() {
        // Examples are inserted into the shell; `<file>` would become a redirection if run as-is.
        for page in PAGES {
            for (_, cmd) in page.examples {
                assert!(!cmd.contains('<'), "{}: placeholder in {cmd:?}", page.name);
            }
        }
    }

    #[test]
    fn only_plain_command_names_are_looked_up_externally() {
        assert_eq!(command_name("  git push "), "git");
        assert!(is_lookup_safe("docker-compose"));
        assert!(is_lookup_safe("g++"));
        assert!(!is_lookup_safe("ls; rm -rf ~"));
        assert!(!is_lookup_safe("$(id)"));
        assert!(!is_lookup_safe("--help"));
        assert!(!is_lookup_safe(""));
        assert!(external("ls; rm -rf ~").is_empty());
    }

    #[test]
    fn strips_terminal_colour_codes() {
        assert_eq!(strip_ansi("\x1b[1;32mtar\x1b[0m -x"), "tar -x");
    }
}
