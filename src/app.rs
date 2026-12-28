use crate::{config::Config, explain, fs as tfs, fuzzy, git, history, pins, run, safety, sys};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::ListState;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// A command that will be handed to the shell. `exec` = run immediately, else just insert for editing.
#[derive(Clone, Debug)]
pub struct Cmd { pub text: String, pub exec: bool, pub preview: bool }
impl Cmd {
    pub fn run(t: impl Into<String>) -> Self { Cmd { text: t.into(), exec: true, preview: false } }
    pub fn edit(t: impl Into<String>) -> Self { Cmd { text: t.into(), exec: false, preview: false } }
    pub fn previewed(mut self) -> Self { self.preview = true; self }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Mode { Menu, Files, History, Find, Git, GitFiles, GitBranches, GitStashes, Run, PinnedCmds, Ports, Actions(PathBuf), Theme, Bookmarks, Explain, ExplainCmd(String) }
impl Mode {
    pub fn title(&self) -> &'static str {
        match self {
            Mode::Menu => "ACTIONS", Mode::Files => "NAVIGATE", Mode::History => "HISTORY", Mode::Find => "SEARCH",
            Mode::Git => "GIT", Mode::GitFiles => "CHANGED FILES", Mode::GitBranches => "BRANCHES", Mode::GitStashes => "STASHES",
            Mode::Run => "RUN", Mode::PinnedCmds => "PINNED CMD", Mode::Ports => "ACTIVE PORTS", Mode::Actions(_) => "FILE ACTIONS",
            Mode::Theme => "THEMES", Mode::Bookmarks => "BOOKMARKS",
            Mode::Explain | Mode::ExplainCmd(_) => "EXPLAIN",
        }
    }
    pub fn auto_search(&self) -> bool { matches!(self, Mode::History | Mode::Find | Mode::Explain) }
}

/// What selecting a menu item does. UI never knows about git/files/etc: it only sees items.
#[derive(Clone, Debug)]
pub enum Outcome { Emit(Cmd), Goto(Mode), Theme(String), ToggleBookmark(PathBuf) }

#[derive(Clone, Debug)]
pub struct Item {
    pub name: String,
    pub desc: String,
    pub icon: &'static str,
    pub out: Outcome,
    pub path: Option<PathBuf>,
    pub is_dir: bool,
}
/// Marks the synthetic "Look up <query>" row in Explain mode.
const LOOKUP_ICON: &str = "⌕";
fn act(name: &str, desc: &str, icon: &'static str, out: Outcome) -> Item {
    Item { name: name.into(), desc: desc.into(), icon, out, path: None, is_dir: false }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    None,
    Cd(PathBuf),
    Run(String),
    Insert(String),
    Quit,
}

pub enum Overlay { Danger(Cmd, &'static str), Preview(Cmd), Description { command: String, text: String } }
#[derive(Default, Clone)]
pub struct Preview { pub title: String, pub lines: Vec<String> }

pub struct App {
    pub cfg: Config,
    pub start_cwd: PathBuf,
    pub cwd: PathBuf,
    pub git: Option<git::GitInfo>,
    pub mode: Mode,
    stack: Vec<Mode>,
    pub items: Vec<Item>,
    pub filtered: Vec<usize>,
    pub sel: usize,
    pub query: String,
    pub searching: bool,
    pub overlay: Option<Overlay>,
    pub preview: Preview,
    pub preview_image: Option<PathBuf>,
    pub image_cache: Option<(PathBuf, u16, u16, Vec<ratatui::text::Line<'static>>)>,
    ctx_cache: Option<Preview>,
    pub entered: Instant,
    pub quit: bool,
    pub result: Option<String>,
    pub notice: Option<String>,
    requested_action: Option<Action>,
    pub state: ListState,
    /// Where the item list was last drawn, for mouse clicks.
    pub list_area: Option<ratatui::layout::Rect>,
    pub show_hidden: bool,
    hist: Option<Vec<String>>,
    pinned_commands: Vec<pins::Pin>,
    pins_path: PathBuf,
    /// Commands run in the embedded shells this session, oldest first. The shell only writes its
    /// history file on exit, so these would otherwise be missing from History.
    session_hist: Vec<String>,
    /// tldr / whatis output per command, so the preview doesn't re-run them on every redraw.
    explain_cache: HashMap<String, Vec<String>>,
}

impl App {
    pub fn new(cfg: Config, cwd: PathBuf) -> App {
        let pins_path = pins::path();
        let (pinned_commands, pins_error) = match pins::load(&pins_path) {
            Ok(commands) => (commands, None),
            Err(e) => (vec![], Some(format!("Cannot load pinned commands: {e}"))),
        };
        let mut a = App {
            show_hidden: cfg.ui.show_hidden, git: git::info(&cwd), start_cwd: cwd.clone(), cwd, cfg,
            mode: Mode::Menu, stack: vec![], items: vec![], filtered: vec![], sel: 0, query: String::new(),
            searching: false, overlay: None, preview: Preview::default(), preview_image: None, image_cache: None, ctx_cache: None, entered: Instant::now(),
            quit: false, result: None, notice: pins_error, requested_action: None, state: ListState::default(), hist: None,
            pinned_commands, pins_path,
            explain_cache: HashMap::new(), session_hist: vec![], list_area: None,
        };
        a.rebuild();
        a
    }

    pub fn anim(&self) -> f32 {
        if !self.cfg.ui.animations { return 1.0; }
        (self.entered.elapsed().as_secs_f32() / 0.18).min(1.0)
    }
    fn rel(&self, p: &Path) -> String {
        let r = p.strip_prefix(&self.cwd).unwrap_or(p);
        tfs::shell_quote(&if r.as_os_str().is_empty() { ".".into() } else { r.to_string_lossy().into_owned() })
    }

    // ---------- item providers ----------
    fn build(&mut self) -> Vec<Item> {
        let editor = self.cfg.editor();
        match self.mode.clone() {
            Mode::Menu => vec![
                act("Navigate", "Browse and jump between directories", "▸", Outcome::Goto(Mode::Files)),
                act("Bookmarks", "Quick jump to pinned & recent directories", "*", Outcome::Goto(Mode::Bookmarks)),
                act("History", "Search your real shell history", "↺", Outcome::Goto(Mode::History)),
                act("Search", "Find files and folders below here", "⌕", Outcome::Goto(Mode::Find)),
                act("Git", "Repository state and operations", "⎇", Outcome::Goto(Mode::Git)),
                act("Run", "Commands discovered in this project", "▶", Outcome::Goto(Mode::Run)),
                act("Pinned Cmd", "Run your pinned commands", "★", Outcome::Goto(Mode::PinnedCmds)),
                act("Ports", "Inspect listening ports & kill processes", "◉", Outcome::Goto(Mode::Ports)),
                act("Explain", "What a command does, in plain words (no man-page jargon)", "?", Outcome::Goto(Mode::Explain)),
                act("Theme", "Choose an accent color theme", "#", Outcome::Goto(Mode::Theme)),
            ],
            Mode::PinnedCmds => self.pinned_commands.iter().map(|pin| act(&pin.command, &pin.description, "★", Outcome::Emit(Cmd::run(pin.command.clone())))).collect(),
            Mode::Bookmarks => {
                let mut v: Vec<Item> = self.cfg.bookmarks.iter().map(|b| {
                    let p = PathBuf::from(b);
                    let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| b.clone());
                    let cmd = format!("cd -- {}", tfs::shell_quote(b));
                    Item { path: Some(p), is_dir: true, ..act(&name, b, "*", Outcome::Emit(Cmd::run(cmd))) }
                }).collect();
                for r in self.cfg.recent_dirs() {
                    let p = PathBuf::from(&r);
                    let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| r.clone());
                    let cmd = format!("cd -- {}", tfs::shell_quote(&r));
                    v.push(Item { path: Some(p), is_dir: true, ..act(&name, &r, "↺", Outcome::Emit(Cmd::run(cmd))) });
                }
                v
            },
            Mode::Theme => {
                let current = self.cfg.ui.accent.trim().to_lowercase();
                let themes = [
                    ("cyan", "Futuristic high-tech cyan (default)", "#"),
                    ("blue", "Electric royal blue", "#"),
                    ("green", "Matrix / terminal emerald green", "#"),
                    ("magenta", "Cyberpunk neon magenta", "#"),
                    ("yellow", "Warm solar amber-yellow", "#"),
                    ("red", "Bold neon crimson red", "#"),
                    ("orange", "Warm retro sunset orange", "#"),
                    ("purple", "Deep vaporwave violet", "#"),
                    ("pink", "Pastel aesthetic rose-pink", "#"),
                    ("peach", "Soft warm aesthetic peach", "#"),
                    ("teal", "Minty fresh sea-teal", "#"),
                    ("white", "Minimalist clean monochrome", "#"),
                ];
                themes.into_iter().map(|(name, desc, icon)| {
                    let is_curr = name == current;
                    let display_name = if is_curr { format!("{name}  [active]") } else { name.to_string() };
                    act(&display_name, desc, icon, Outcome::Theme(name.to_string()))
                }).collect()
            },
            Mode::Explain => explain::PAGES.iter()
                .map(|page| act(page.name, page.summary, "?", Outcome::Goto(Mode::ExplainCmd(page.name.into()))))
                .collect(),
            Mode::ExplainCmd(name) => {
                let mut v: Vec<Item> = explain::lookup(&name).map(|page| page.examples.iter()
                    .map(|(what, cmd)| act(what, cmd, "›", Outcome::Emit(Cmd::edit(*cmd))))
                    .collect()).unwrap_or_default();
                if explain::is_lookup_safe(&name) {
                    if explain::lookup(&name).is_none() {
                        v.push(act("Show its built-in help", &format!("{name} --help"), "›", Outcome::Emit(Cmd::edit(format!("{name} --help")))));
                    }
                    v.push(act("Open the full manual", &format!("man {name}"), "›", Outcome::Emit(Cmd::run(format!("man {name}")))));
                }
                v
            }
            Mode::Files => tfs::list_dir(&self.cwd, self.show_hidden).into_iter().map(|e| self.path_action(e.name, e.path, e.is_dir, &editor)).collect(),
            Mode::Find => tfs::walk(&self.cwd, self.show_hidden, 4, 5000).into_iter().map(|e| self.path_action(e.name, e.path, e.is_dir, &editor)).collect(),
            Mode::History => {
                if self.hist.is_none() { self.hist = Some(history::load()); }
                let session = self.session_hist.iter().rev();
                let saved = self.hist.as_ref().unwrap().iter().filter(|c| !self.session_hist.contains(c));
                session.chain(saved).map(|c| act(c, "", "·", Outcome::Emit(Cmd::run(c.clone())))).collect()
            }
            Mode::Git => {
                if self.git.is_none() { return vec![]; }
                let r = |n: &str, d: &str, c: &str| act(n, d, "⎇", Outcome::Emit(Cmd::run(c)));
                vec![
                    act("Changed files", "Stage, unstage, or inspect modified files", "⎇", Outcome::Goto(Mode::GitFiles)),
                    act("Branches", "Switch branches with commit log preview", "⎇", Outcome::Goto(Mode::GitBranches)),
                    act("Stashes", "Inspect and pop saved stashes", "⎇", Outcome::Goto(Mode::GitStashes)),
                    r("Status", "Short status with branch", "git status -sb"),
                    r("Diff", "Unstaged changes", "git diff"),
                    r("Commits", "Last 20 commits", "git log --oneline -n 20"),
                    act("Pull", "Fast-forward only, with preview", "⎇", Outcome::Emit(Cmd::run("git pull --ff-only").previewed())),
                    act("Push", "Push current branch, with preview", "⎇", Outcome::Emit(Cmd::run("git push").previewed())),
                ]
            }
            Mode::GitFiles => git::changed_files(&self.cwd).into_iter().map(|(st, p)| {
                let name = format!("{:<2} {}", st.trim(), p.strip_prefix(&self.cwd).unwrap_or(&p).display());
                Item { path: Some(p.clone()), out: Outcome::Goto(Mode::Actions(p)), ..act(&name, &st, "·", Outcome::Goto(Mode::Menu)) }
            }).collect(),
            Mode::GitBranches => git::branches(&self.cwd).into_iter().map(|b| {
                let cmd = format!("git switch {}", tfs::shell_quote(&b.target));
                act(&b.name, &b.subject, "⎇", Outcome::Emit(Cmd::run(cmd)))
            }).collect(),
            Mode::GitStashes => git::stashes(&self.cwd).into_iter().map(|(r, desc)| {
                let cmd = format!("git stash pop {}", tfs::shell_quote(&r));
                act(&r, &desc, "⎇", Outcome::Emit(Cmd::run(cmd)))
            }).collect(),
            Mode::Run => {
                let root = self.git.as_ref().map(|g| g.root.as_path());
                run::discover(&self.cwd, root).into_iter().map(|r| act(&r.cmd, &r.source, "▶", Outcome::Emit(Cmd::run(r.cmd.clone())))).collect()
            }
            Mode::Ports => sys::listening_ports().into_iter().map(|p| {
                let name = format!(":{:<6} {}", p.port, p.proc_name);
                let desc = format!("PID {}", p.pid);
                act(&name, &desc, "◉", Outcome::Emit(Cmd::run(format!("kill -9 {}", p.pid))))
            }).collect(),
            Mode::Actions(p) => {
                let q = self.rel(&p);
                let is_dir = p.is_dir();
                let mut v = vec![];
                if is_dir {
                    v.push(act("Go here", "cd into this directory", "▸", Outcome::Emit(Cmd::run(format!("cd -- {}", tfs::shell_quote(&p.to_string_lossy()))))));
                    if let Some(op) = system_opener() {
                        v.push(act("Open file manager", "Open in default file manager", "▸", Outcome::Emit(Cmd::run(format!("{op} {}", tfs::shell_quote(&p.to_string_lossy()))))));
                    }
                    let is_b = self.cfg.is_bookmarked(&p.to_string_lossy());
                    let label = if is_b { "Unpin bookmark" } else { "Bookmark folder" };
                    let desc = if is_b { "Remove from pinned bookmarks" } else { "Pin to quick bookmarks list" };
                    v.push(act(label, desc, "*", Outcome::ToggleBookmark(p.clone())));
                }
                else {
                    v.push(act("Open", "Open in your editor", "▸", Outcome::Emit(Cmd::run(format!("{editor} {q}")))));
                    if let Some(op) = system_opener() {
                        v.push(act("Open with app", "Open in default system application", "▸", Outcome::Emit(Cmd::run(format!("{op} {q}")))));
                    }
                }
                v.push(match clipboard() {
                    Some(c) => act("Copy path", "Copy absolute path to clipboard", "▸", Outcome::Emit(Cmd::run(format!("printf %s {} | {c}", tfs::shell_quote(&p.to_string_lossy()))))),
                    None => act("Print path", "No clipboard tool found", "▸", Outcome::Emit(Cmd::run(format!("echo {}", tfs::shell_quote(&p.to_string_lossy()))))),
                });
                if self.git.is_some() && !is_dir {
                    v.push(act("Git diff", "Changes vs HEAD", "⎇", Outcome::Emit(Cmd::run(format!("git diff HEAD -- {q}")))));
                    v.push(act("Git history", "Commits touching this file", "⎇", Outcome::Emit(Cmd::run(format!("git log --oneline -n 20 -- {q}")))));
                    v.push(act("Blame", "Per-line authorship", "⎇", Outcome::Emit(Cmd::run(format!("git blame {q}")))));
                    v.push(act("Discard changes", "Restore working-tree file to HEAD", "!", Outcome::Emit(Cmd::run(format!("git checkout -- {q}")))));
                }
                v.push(act("Rename", "Pre-fills mv; you edit the target", "▸", Outcome::Emit(Cmd::edit(format!("mv -- {q} {q}")))));
                v.push(act("Delete", "Always asks for confirmation", "!", Outcome::Emit(Cmd::run(format!("rm {}-- {q}", if is_dir { "-r " } else { "" })))));
                v
            }
        }
    }

    fn path_action(&self, name: String, path: PathBuf, is_dir: bool, editor: &str) -> Item {
        let q = self.rel(&path);
        let out = if is_dir {
            Outcome::Emit(Cmd::run(format!("cd -- {}", tfs::shell_quote(&path.to_string_lossy()))))
        } else if is_image(&path) {
            match system_opener() {
                Some(op) => Outcome::Emit(Cmd::run(format!("{op} {q}"))),
                None => Outcome::Goto(Mode::Actions(path.clone())),
            }
        } else {
            Outcome::Emit(Cmd::run(format!("{editor} {q}")))
        };
        let shown = if is_dir && !name.ends_with('/') { format!("{name}/") } else { name };
        let icon = if is_dir {
            if self.cfg.is_bookmarked(&path.to_string_lossy()) { "*" } else { "▸" }
        } else {
            "·"
        };
        Item { path: Some(path), is_dir, ..act(&shown, "", icon, out) }
    }

    // ---------- state helpers ----------
    pub fn current(&self) -> Option<usize> { self.filtered.get(self.sel).copied() }

    fn rebuild(&mut self) {
        let current_path = self.current().and_then(|i| self.items.get(i).and_then(|a| a.path.clone()));
        let old_sel = self.sel;
        self.items = self.build();
        self.refilter();
        if let Some(target) = current_path {
            if let Some(pos) = self.filtered.iter().position(|&idx| self.items.get(idx).and_then(|a| a.path.as_ref()) == Some(&target)) {
                self.sel = pos;
            } else if !self.filtered.is_empty() {
                self.sel = old_sel.min(self.filtered.len() - 1);
            }
        } else if !self.filtered.is_empty() {
            self.sel = old_sel.min(self.filtered.len() - 1);
        }
        self.update_preview();
    }
    fn refilter(&mut self) {
        if self.mode == Mode::Explain {
            self.items.retain(|item| item.icon != LOOKUP_ICON);
        }
        let q = &self.query;
        let mut v: Vec<(usize, i64)> = self.items.iter().enumerate().filter_map(|(i, a)| fuzzy::score(q, &a.name).map(|s| (i, s))).collect();
        if !q.is_empty() { v.sort_by(|a, b| b.1.cmp(&a.1)); }
        self.filtered = v.into_iter().map(|x| x.0).collect();
        if self.mode == Mode::Explain {
            // Any command can be explained, not just the built-in ones: offer a lookup for the query.
            let name = explain::command_name(&self.query).to_string();
            if explain::is_lookup_safe(&name) && explain::lookup(&name).is_none() {
                self.items.push(act(&format!("Look up \"{name}\""), "Not in tman's list: try tldr / whatis / man", LOOKUP_ICON, Outcome::Goto(Mode::ExplainCmd(name))));
                self.filtered.push(self.items.len() - 1);
            }
        }
        self.sel = 0;
        self.update_preview();
    }
    fn goto(&mut self, m: Mode) {
        let old = std::mem::replace(&mut self.mode, m);
        self.stack.push(old);
        self.enter_mode();
    }
    fn enter_mode(&mut self) {
        self.query.clear();
        self.searching = self.mode.auto_search();
        self.entered = Instant::now();
        self.rebuild();
    }
    fn back(&mut self) {
        match self.mode {
            Mode::Menu => self.request_action(Action::Quit),
            _ => { self.mode = self.stack.pop().unwrap_or(Mode::Menu); self.enter_mode(); }
        }
    }
    fn chdir(&mut self, p: PathBuf, select: Option<PathBuf>) {
        self.cwd = p;
        self.git = git::info(&self.cwd);
        self.ctx_cache = None;
        self.query.clear();
        self.rebuild();
        if let Some(s) = select {
            let pos = self.filtered.iter().position(|&i| self.items[i].path.as_deref() == Some(s.as_path()));
            if let Some(pos) = pos { self.sel = pos; self.update_preview(); }
        }
    }
    pub fn follow_shell_cwd(&mut self, cwd: PathBuf) {
        if !cwd.is_absolute() || !cwd.is_dir() {
            return;
        }
        // The embedded shell is now really in `cwd`: commands no longer need a `cd -- … &&` prefix,
        // and `Q` must compare against this directory, not the one tman was launched from.
        self.start_cwd = cwd.clone();
        if cwd == self.cwd {
            return;
        }
        self.cwd = cwd;
        self.git = git::info(&self.cwd);
        self.ctx_cache = None;
        self.rebuild();
    }
    /// Pasted text goes into the search box when it is open; otherwise it is ignored rather than
    /// being replayed as hotkeys.
    pub fn paste(&mut self, text: &str) {
        if let Some(Overlay::Description { text: description, .. }) = &mut self.overlay {
            description.extend(text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(200usize.saturating_sub(description.chars().count())));
            return;
        }
        if !self.searching || self.overlay.is_some() { return; }
        let clean: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        self.query.push_str(clean.trim_end());
        self.refilter();
    }
    pub fn record_shell_command(&mut self, line: String) {
        let line = line.trim().to_string();
        if line.is_empty() { return; }
        self.session_hist.retain(|c| *c != line);
        self.session_hist.push(line);
    }
    pub fn refresh_after_shell_command(&mut self) {
        self.git = git::info(&self.cwd);
        self.ctx_cache = None;
        self.rebuild();
    }
    /// Selects the `row`-th visible item (mouse click). Returns false if there is no such row.
    pub fn select_row(&mut self, row: usize) -> bool {
        if row >= self.filtered.len() { return false; }
        self.sel = row;
        self.update_preview();
        true
    }
    /// Mouse wheel over the list.
    pub fn scroll_selection(&mut self, rows: isize) {
        self.move_sel(rows);
    }
    fn move_sel(&mut self, d: isize) {
        if self.filtered.is_empty() { return; }
        self.sel = (self.sel as isize + d).clamp(0, self.filtered.len() as isize - 1) as usize;
        self.update_preview();
    }

    // ---------- preview / context ----------
    pub fn update_preview(&mut self) {
        self.preview_image = None;
        let Some(a) = self.current().map(|i| self.items[i].clone()) else {
            self.preview = if self.mode == Mode::Menu {
                self.cached_context()
            } else if self.mode == Mode::Bookmarks {
                Preview {
                    title: "BOOKMARKS".into(),
                    lines: vec![
                        "No bookmarks pinned yet.".into(),
                        String::new(),
                        "How to pin bookmarks:".into(),
                        "  - Navigate to any directory and press [b]".into(),
                        "  - Or press [b] from the main dashboard".into(),
                        "  - Press [d] or [x] inside Bookmarks to remove".into(),
                    ],
                }
            } else {
                Preview::default()
            };
            return;
        };
        let mode = self.mode.clone();
        self.preview = match mode {
            Mode::PinnedCmds => {
                Preview { title: "PINNED COMMAND".into(), lines: vec![a.name.clone(), String::new(), a.desc.clone(), String::new(), "Enter: run · Tab: edit · d: description · Ctrl+G: unpin".into()] }
            }
            Mode::Menu => self.cached_context(),
            Mode::GitFiles => {
                let p = a.path.clone().unwrap();
                let mut lines = git::diff_preview(&self.cwd, &p, 80);
                if lines.is_empty() { lines = tfs::head(&p, 80); }
                Preview { title: a.name.trim().to_string(), lines }
            }
            Mode::GitBranches => {
                let lines = git::branch_log(&self.cwd, &a.name, 25);
                Preview { title: format!("BRANCH: {}", a.name), lines }
            }
            Mode::GitStashes => {
                let lines = git::stash_preview(&self.cwd, &a.name, 80);
                Preview { title: format!("STASH: {}", a.name), lines }
            }
            Mode::Files | Mode::Find => {
                let p = a.path.clone().unwrap();
                if !a.is_dir && is_image(&p) {
                    self.preview_image = Some(p);
                    Preview { title: a.name.clone(), lines: vec![] }
                } else {
                    let lines = if a.is_dir { tfs::list_dir(&p, self.show_hidden).into_iter().take(80).map(|e| if e.is_dir { format!("▸ {}/", e.name) } else { format!("  {}", e.name) }).collect() } else { tfs::head(&p, 80) };
                    Preview { title: a.name.clone(), lines }
                }
            }
            Mode::Bookmarks => {
                let p = a.path.clone().unwrap_or_else(|| PathBuf::from(&a.desc));
                let mut lines = vec![
                    format!("Pinned Directory: {}", a.name),
                    format!("Path: {}", p.display()),
                    String::new(),
                    "Press Enter to jump into this folder.".to_string(),
                    "Press [d] or [x] to unpin this bookmark.".to_string(),
                    String::new(),
                    "Contents:".to_string(),
                ];
                if p.is_dir() {
                    for e in tfs::list_dir(&p, false).into_iter().take(25) {
                        lines.push(if e.is_dir { format!("  ▸ {}/", e.name) } else { format!("    {}", e.name) });
                    }
                } else {
                    lines.push("  (Folder not found on disk)".to_string());
                }
                Preview { title: format!("BOOKMARK: {}", a.name), lines }
            }
            Mode::Explain => {
                let name = match &a.out { Outcome::Goto(Mode::ExplainCmd(n)) => n.clone(), _ => a.name.clone() };
                let lines = if a.icon == LOOKUP_ICON && !self.explain_cache.contains_key(&name) {
                    // Don't run tldr/whatis on every keystroke while the name is still being typed.
                    vec![format!("Press Enter to look up \"{name}\" with tldr / whatis.")]
                } else {
                    self.explain_lines(&name, None)
                };
                Preview { title: name, lines }
            }
            Mode::ExplainCmd(name) => {
                let picked = match &a.out { Outcome::Emit(c) => Some((a.name.clone(), c.text.clone())), _ => None };
                Preview { title: name.clone(), lines: self.explain_lines(&name, picked) }
            }
            Mode::Theme => {
                let color_name = a.name.trim_end_matches("  [active]");
                let lines = vec![
                    format!("Theme: {color_name}"),
                    a.desc.clone(),
                    String::new(),
                    "Press Enter to apply & save this theme.".to_string(),
                    format!("Saved to: {}", crate::config::path().display()),
                    String::new(),
                    "Preview palette:".to_string(),
                    format!("  ❯ [████████]  {color_name}"),
                    "  ⎇ main  +2 ~1 ?0".to_string(),
                ];
                Preview { title: format!("THEME: {}", color_name.to_uppercase()), lines }
            }
            _ => {
                let mut lines = vec![];
                if let Outcome::Emit(c) = &a.out {
                    lines.push("Command".to_string());
                    lines.extend(c.text.lines().map(|l| format!("  {l}")));
                    if let Some(r) = safety::classify(&c.text) { lines.push(String::new()); lines.push(format!("[WARN] {r}")); }
                }
                if !a.desc.is_empty() { lines.push(String::new()); lines.push(a.desc.clone()); }
                Preview { title: a.name.clone(), lines }
            }
        };
    }
    fn explain_lines(&mut self, name: &str, picked: Option<(String, String)>) -> Vec<String> {
        let mut l = vec![];
        if let Some(page) = explain::lookup(name) {
            l.push("━━━ WHAT IT DOES ━━━━━━━━━━━━━━━━━━━━━".into());
            l.push(format!("  {}", page.summary));
            l.push(String::new());
            match picked {
                Some((what, cmd)) => {
                    l.push("━━━ THIS EXAMPLE ━━━━━━━━━━━━━━━━━━━━━".into());
                    l.push(format!("  {what}"));
                    l.push(format!("  $ {cmd}"));
                    if let Some(r) = safety::classify(&cmd) { l.push(String::new()); l.push(format!("[WARN] {r}")); }
                    l.push(String::new());
                    l.push("Enter puts it in your shell so you can change the names first;".into());
                    l.push("it only runs when you press Enter there.".into());
                }
                None => {
                    l.push("━━━ COMMON USES ━━━━━━━━━━━━━━━━━━━━━━".into());
                    for (what, cmd) in page.examples {
                        l.push(format!("  {what}"));
                        l.push(format!("    $ {cmd}"));
                    }
                    l.push(String::new());
                    l.push("Enter: pick an example to drop into your shell.".into());
                }
            }
            return l;
        }
        if !explain::is_lookup_safe(name) {
            return vec!["Type a command name, e.g. tar, grep, chmod.".into()];
        }
        let found = self.explain_cache.entry(name.to_string()).or_insert_with(|| explain::external(name)).clone();
        l.push(format!("━━━ {name} ━━━━━━━━━━━━━━━━━━━━━━━━━━━━"));
        if found.is_empty() {
            l.push("  tman has no plain-English page for this one, and neither".into());
            l.push("  `tldr` nor `whatis` knew it. Is it installed? Try its --help.".into());
            l.push(String::new());
            l.push("Tip: install tldr for short, example-first help on almost".into());
            l.push("any command (sudo dnf install tldr / sudo apt install tldr).".into());
        } else {
            l.extend(found);
        }
        l
    }
    fn cached_context(&mut self) -> Preview {
        if let Some(c) = &self.ctx_cache { return c.clone(); }
        let c = self.context();
        self.ctx_cache = Some(c.clone());
        c
    }
    fn context(&self) -> Preview {
        let mut l = vec![];

        l.push("━━━ SYSTEM VITALS ━━━━━━━━━━━━━━━━━━━━".to_string());
        if let Some(batt) = sys::battery() {
            l.push(format!("  Power:   {batt}"));
        }
        l.push(format!("  Uptime:  {}", sys::uptime()));
        l.push(format!("  Load:    {}", sys::cpu_load()));
        if let Some(mem) = sys::memory() {
            l.push(format!("  RAM:     {}", mem));
        }
        if let Some((free, used_pct)) = sys::disk_space(&self.cwd) {
            l.push(format!("  Disk:    {free} free ({used_pct} used)"));
        }
        l.push(String::new());

        l.push("━━━ CONTEXT ━━━━━━━━━━━━━━━━━━━━━━━━━━".to_string());
        l.push(format!("  Dir:     {}", tfs::display_path(&self.cwd)));
        match &self.git {
            Some(g) => l.push(format!("  Git:     ⎇ {}  +{} ~{} ?{}", g.branch, g.staged, g.modified, g.untracked)),
            None => l.push("  Git:     not a git repository".into()),
        }
        let k = run::kinds(&self.cwd, self.git.as_ref().map(|g| g.root.as_path()));
        if !k.is_empty() { l.push(format!("  Project: {}", k.join(", "))); }
        if self.cfg.is_bookmarked(&self.cwd.to_string_lossy()) {
            l.push("  Status:  Pinned in Bookmarks".to_string());
        }
        l.push(String::new());

        l.push("━━━ DIRECTORY CONTENTS ━━━━━━━━━━━━━━━".to_string());
        for e in tfs::list_dir(&self.cwd, self.show_hidden).into_iter().take(30) {
            l.push(if e.is_dir { format!("▸ {}/", e.name) } else { format!("  {}", e.name) });
        }
        Preview { title: "MISSION CONTROL".into(), lines: l }
    }

    // ---------- output ----------
    fn emit(&mut self, mut c: Cmd) {
        // The shell's real cwd is start_cwd; if we browsed elsewhere, make that explicit in the command.
        if self.cwd != self.start_cwd && !c.text.starts_with("cd ") && !matches!(self.mode, Mode::Explain | Mode::ExplainCmd(_)) {
            c.text = format!("cd -- {} && {}", tfs::shell_quote(&self.cwd.to_string_lossy()), c.text);
        }
        // Inserted commands only land in the prompt; the user still has to press Enter there.
        if self.cfg.safety.confirm_destructive && c.exec {
            if let Some(r) = safety::classify(&c.text) { self.overlay = Some(Overlay::Danger(c, r)); return; }
        }
        if c.preview { self.overlay = Some(Overlay::Preview(c)); } else { self.finish(c); }
    }
    fn finish(&mut self, c: Cmd) {
        self.request_action(if c.exec {
            Action::Run(c.text)
        } else {
            Action::Insert(c.text)
        });
    }
    fn request_action(&mut self, action: Action) {
        self.requested_action = Some(action);
    }
    fn activate(&mut self, edit: bool) {
        let Some(i) = self.current() else { return };
        let a = self.items[i].clone();
        match a.out {
            Outcome::Goto(m) => self.goto(m),
            Outcome::Emit(mut c) => { if edit { c.exec = false; } self.emit(c) }
            Outcome::Theme(c) => {
                self.cfg.set_accent(&c);
                self.rebuild();
            }
            Outcome::ToggleBookmark(p) => {
                self.cfg.toggle_bookmark(p.to_string_lossy().to_string());
                self.ctx_cache = None;
                self.rebuild();
            }
        }
    }

    // ---------- input ----------
    pub fn on_key(&mut self, k: KeyEvent) -> Action {
        self.requested_action = None;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if matches!(self.overlay, Some(Overlay::Description { .. })) {
            let ov = self.overlay.take().unwrap();
            self.on_overlay_key(ov, k);
            return self.take_action();
        }
        if ctrl && matches!(k.code, KeyCode::Char('c') | KeyCode::Char('d')) {
            self.request_action(Action::Quit);
            return self.take_action();
        }
        if self.mode == Mode::PinnedCmds && !self.searching && !ctrl && k.code == KeyCode::Char('d') {
            if let Some(i) = self.current() {
                self.overlay = Some(Overlay::Description { command: self.items[i].name.clone(), text: self.items[i].desc.clone() });
            }
            return self.take_action();
        }
        if let Some(ov) = self.overlay.take() {
            self.on_overlay_key(ov, k);
            return self.take_action();
        }
        if ctrl && k.code == KeyCode::Char('g') && matches!(self.mode, Mode::History | Mode::Run | Mode::PinnedCmds) {
            if let Some(Outcome::Emit(cmd)) = self.current().map(|i| self.items[i].out.clone()) {
                match pins::toggle(&self.pins_path, &cmd.text) {
                    Ok((commands, added)) => {
                        self.pinned_commands = commands;
                        self.notice = Some(if added { "Command added to Pinned Cmd." } else { "Command unpinned." }.into());
                        self.rebuild();
                    }
                    Err(e) => self.notice = Some(format!("Cannot save pinned commands: {e}")),
                }
            }
            return self.take_action();
        }
        match k.code {
            KeyCode::Esc => {
                if !self.query.is_empty() { self.query.clear(); self.refilter(); }
                else if self.searching && !self.mode.auto_search() { self.searching = false; }
                // Esc steps back one level (Git → Branches → Esc → Git); only the main menu closes.
                else if self.mode != Mode::Menu { self.back(); }
                else { self.request_action(Action::Quit); }
            }
            KeyCode::Up => self.move_sel(-1),
            KeyCode::Down => self.move_sel(1),
            KeyCode::PageUp => self.move_sel(-10),
            KeyCode::PageDown => self.move_sel(10),
            KeyCode::Home => self.move_sel(-(self.sel as isize)),
            KeyCode::End => self.move_sel(isize::MAX / 2),
            KeyCode::Char('p') if ctrl => self.move_sel(-1),
            KeyCode::Char('n') if ctrl => self.move_sel(1),
            KeyCode::Char('u') if ctrl => { self.query.clear(); self.refilter(); }
            KeyCode::Enter => self.activate(false),
            KeyCode::Tab => {
                let is_path_mode = matches!(self.mode, Mode::Files | Mode::Find);
                match self.current().and_then(|i| self.items[i].path.clone()) {
                    Some(p) if is_path_mode => self.goto(Mode::Actions(p)),
                    _ => self.activate(true),
                }
            }
            KeyCode::Backspace => {
                if self.searching && !self.query.is_empty() { self.query.pop(); self.refilter(); }
                else if self.mode == Mode::Files { self.parent(); } else if !self.searching || self.mode.auto_search() { self.back(); }
            }
            KeyCode::Left if !self.searching || self.query.is_empty() => { if self.mode == Mode::Files { self.parent() } else { self.back() } }
            KeyCode::Right if !self.searching || self.query.is_empty() => match (&self.mode, self.current()) {
                (Mode::Files, Some(i)) => { if self.items[i].is_dir { let p = self.items[i].path.clone().unwrap(); self.chdir(p, None); } }
                (Mode::Menu | Mode::Git | Mode::GitFiles | Mode::Run | Mode::PinnedCmds | Mode::Explain, Some(_)) => self.activate(false),
                _ => {}
            },
            KeyCode::Char(c) if !ctrl && self.searching => { self.query.push(c); self.refilter(); }
            KeyCode::Char('/') if self.mode != Mode::Menu => self.searching = true,
            KeyCode::Char('q') => self.request_action(Action::Quit),
            KeyCode::Char('Q') if !self.searching => {
                if self.cwd != self.start_cwd {
                    self.request_action(Action::Cd(self.cwd.clone()));
                } else {
                    self.request_action(Action::Quit);
                }
            }
            KeyCode::Char('m') => { self.stack.clear(); self.mode = Mode::Menu; self.enter_mode(); }
            KeyCode::Char(' ') if !self.searching && self.mode == Mode::GitFiles => {
                if let Some(i) = self.current() {
                    if let Some(p) = self.items[i].path.clone() {
                        let st = self.items[i].desc.clone();
                        git::toggle_stage(&self.cwd, &p, &st);
                        self.git = git::info(&self.cwd);
                        self.ctx_cache = None;
                        self.rebuild();
                    }
                }
            }
            KeyCode::Char('b') if !self.searching => {
                self.ctx_cache = None;
                match self.mode {
                    Mode::Files => {
                        if let Some(i) = self.current() {
                            if let Some(p) = &self.items[i].path {
                                if p.is_dir() {
                                    self.cfg.toggle_bookmark(p.to_string_lossy().to_string());
                                    self.rebuild();
                                    return self.take_action();
                                }
                            }
                        }
                        self.cfg.toggle_bookmark(self.cwd.to_string_lossy().to_string());
                        self.rebuild();
                    }
                    Mode::Menu => {
                        self.cfg.toggle_bookmark(self.cwd.to_string_lossy().to_string());
                        self.rebuild();
                    }
                    Mode::Bookmarks => {
                        if let Some(i) = self.current() {
                            let path_str = self.items[i].desc.clone();
                            self.cfg.remove_bookmark(&path_str);
                            self.rebuild();
                        }
                    }
                    _ => {}
                }
            }
            KeyCode::Char('d' | 'x') if !self.searching && self.mode == Mode::Bookmarks => {
                if let Some(i) = self.current() {
                    let path_str = self.items[i].desc.clone();
                    self.cfg.remove_bookmark(&path_str);
                    self.rebuild();
                }
            }
            KeyCode::Char('j') => self.move_sel(1),
            KeyCode::Char('k') => self.move_sel(-1),
            KeyCode::Char('.') if self.mode == Mode::Files => { self.show_hidden = !self.show_hidden; self.rebuild(); }
            _ => {}
        }
        self.take_action()
    }
    fn take_action(&mut self) -> Action {
        self.requested_action.take().unwrap_or(Action::None)
    }
    fn parent(&mut self) {
        if let Some(p) = self.cwd.parent().map(|p| p.to_path_buf()) {
            let old = self.cwd.clone();
            self.chdir(p, Some(old));
        }
    }
    fn on_overlay_key(&mut self, ov: Overlay, k: KeyEvent) {
        if let Overlay::Description { command, mut text } = ov {
            match k.code {
                KeyCode::Enter => match pins::describe(&self.pins_path, &command, &text) {
                    Ok(commands) => { self.pinned_commands = commands; self.notice = Some("Description saved.".into()); self.rebuild(); }
                    Err(e) => { self.notice = Some(format!("Cannot save description: {e}")); self.overlay = Some(Overlay::Description { command, text }); }
                },
                KeyCode::Esc => {}
                KeyCode::Backspace => { text.pop(); self.overlay = Some(Overlay::Description { command, text }); }
                KeyCode::Char(c) if !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) && text.chars().count() < 200 => {
                    text.push(c);
                    self.overlay = Some(Overlay::Description { command, text });
                }
                _ => self.overlay = Some(Overlay::Description { command, text }),
            }
            return;
        }
        match (ov, k.code) {
            (Overlay::Danger(c, _) | Overlay::Preview(c), KeyCode::Enter) => self.finish(c),
            (Overlay::Danger(mut c, _) | Overlay::Preview(mut c), KeyCode::Char('e' | 'E')) => { c.exec = false; self.finish(c) }
            (_, KeyCode::Esc | KeyCode::Char('n')) => {}
            (ov, _) => self.overlay = Some(ov),
        }
    }
}

pub fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp"))
}

pub fn clipboard() -> Option<&'static str> {
    let path = std::env::var_os("PATH")?;
    [("pbcopy", "pbcopy"), ("wl-copy", "wl-copy"), ("xclip", "xclip -selection clipboard"), ("xsel", "xsel -b -i")]
        .into_iter()
        .find(|(bin, _)| std::env::split_paths(&path).any(|d| d.join(bin).is_file()))
        .map(|(_, cmd)| cmd)
}

fn system_opener() -> Option<&'static str> {
    let path = std::env::var_os("PATH")?;
    [("xdg-open", "xdg-open"), ("open", "open")]
        .into_iter()
        .find(|(bin, _)| std::env::split_paths(&path).any(|d| d.join(bin).is_file()))
        .map(|(_, cmd)| cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_handler_returns_quit_action_without_exiting_app() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        let action = app.on_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert_eq!(action, Action::Quit);
        assert!(!app.quit);
    }

    #[test]
    fn finishing_command_returns_run_action_without_exiting_app() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        app.finish(Cmd::run("git status"));
        assert_eq!(app.take_action(), Action::Run("git status".into()));
        assert!(!app.quit);
    }

    #[test]
    fn shell_cwd_refreshes_hud_context_and_ignores_missing_directories() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        let cwd = std::env::temp_dir();
        app.follow_shell_cwd(cwd.clone());
        assert_eq!(app.cwd, cwd);
        assert!(app
            .preview
            .lines
            .iter()
            .any(|line| line.contains(&tfs::display_path(&cwd))));

        app.refresh_after_shell_command();
        app.follow_shell_cwd(cwd.join("missing-tman-test-directory"));
        assert_eq!(app.cwd, cwd);
    }

    fn press(app: &mut App, code: KeyCode) -> Action {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn explain_mode_shows_plain_help_and_inserts_examples_without_running_them() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        app.goto(Mode::Explain);
        assert!(app.searching, "explain mode starts with the search box open");
        for c in "tar".chars() { press(&mut app, KeyCode::Char(c)); }
        let top = app.current().map(|i| app.items[i].name.clone());
        assert_eq!(top.as_deref(), Some("tar"));
        assert!(app.preview.lines.iter().any(|l| l.contains("Packs many files")));

        press(&mut app, KeyCode::Enter);
        assert_eq!(app.mode, Mode::ExplainCmd("tar".into()));
        assert!(app.items.iter().any(|i| i.name == "Open the full manual"));
        let action = press(&mut app, KeyCode::Enter);
        assert!(matches!(action, Action::Insert(cmd) if cmd.starts_with("tar ")), "examples are inserted for editing, never run");
    }

    #[test]
    fn explain_mode_offers_a_lookup_for_unknown_commands_without_running_it_while_typing() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        app.goto(Mode::Explain);
        for c in "zzqtman".chars() { press(&mut app, KeyCode::Char(c)); }
        let row = app.current().map(|i| app.items[i].clone()).unwrap();
        assert_eq!(row.icon, LOOKUP_ICON);
        assert!(app.explain_cache.is_empty(), "no external lookup while typing");
        assert!(app.preview.lines[0].starts_with("Press Enter"));
        // Typing more replaces the lookup row instead of piling up new ones.
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(app.items.iter().filter(|i| i.icon == LOOKUP_ICON).count(), 1);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.mode, Mode::ExplainCmd("zzqtmanx".into()));
        assert!(app.items.iter().any(|i| i.name == "Open the full manual"));
    }

    #[test]
    fn commands_run_in_the_embedded_shell_show_up_first_in_history() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        app.hist = Some(vec!["ls -la".into(), "git status".into()]);
        app.record_shell_command("git status".into());
        app.record_shell_command("  cargo test  ".into());
        app.record_shell_command(String::new());
        app.goto(Mode::History);
        let names: Vec<_> = app.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["cargo test", "git status", "ls -la"]);
    }

    #[test]
    fn pin_history_and_project_commands_without_changing_directory_bookmarks() {
        let dir = std::env::temp_dir().join(format!("tman-app-pins-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        app.pins_path = dir.join("pins.json");
        app.pinned_commands.clear();
        app.cfg.bookmarks = vec!["/existing/bookmark".into()];
        app.hist = Some(vec!["du -h --max-depth=1 | sort -h".into()]);
        app.goto(Mode::History);
        app.on_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert_eq!(pins::load(&app.pins_path).unwrap()[0].command, app.hist.as_ref().unwrap()[0]);
        app.goto(Mode::Menu);
        assert!(!app.items.iter().any(|item| item.name == "du -h --max-depth=1 | sort -h"));
        app.sel = app.filtered.iter().position(|&i| app.items[i].name == "Pinned Cmd").unwrap();
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.mode, Mode::PinnedCmds);
        app.sel = app.filtered.iter().position(|&i| app.items[i].name == "du -h --max-depth=1 | sort -h").unwrap();
        press(&mut app, KeyCode::Char('d'));
        app.paste("Folder sizes");
        press(&mut app, KeyCode::Enter);
        assert_eq!(pins::load(&app.pins_path).unwrap()[0].description, "Folder sizes");
        assert_eq!(app.items[app.current().unwrap()].desc, "Folder sizes");
        press(&mut app, KeyCode::Char('d'));
        press(&mut app, KeyCode::Char('x'));
        press(&mut app, KeyCode::Esc);
        assert_eq!(pins::load(&app.pins_path).unwrap()[0].description, "Folder sizes");
        assert_eq!(press(&mut app, KeyCode::Tab), Action::Insert("du -h --max-depth=1 | sort -h".into()));
        assert_eq!(press(&mut app, KeyCode::Enter), Action::Run("du -h --max-depth=1 | sort -h".into()));
        app.on_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert!(pins::load(&app.pins_path).unwrap().is_empty());
        assert_eq!(app.cfg.bookmarks, ["/existing/bookmark"]);
        app.goto(Mode::Run);
        let command = match &app.items[app.current().unwrap()].out { Outcome::Emit(cmd) => cmd.text.clone(), _ => panic!("expected command") };
        app.on_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert_eq!(pins::load(&app.pins_path).unwrap()[0].command, command);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn paste_fills_the_search_box_and_never_fires_hotkeys() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        app.paste("q");
        assert!(!app.quit && app.query.is_empty(), "paste outside search is ignored");
        app.goto(Mode::Explain);
        app.paste("tar\n");
        assert_eq!(app.query, "tar");
    }

    #[test]
    fn esc_goes_back_one_level_and_only_closes_from_the_main_menu() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        app.goto(Mode::Theme);
        app.goto(Mode::Bookmarks);
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert_eq!(app.mode, Mode::Theme);
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert_eq!(app.mode, Mode::Menu);
        assert_eq!(press(&mut app, KeyCode::Esc), Action::Quit);
    }

    #[test]
    fn auto_search_modes_clear_the_query_before_going_back() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        app.goto(Mode::Explain);
        press(&mut app, KeyCode::Char('t'));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.mode, Mode::Explain);
        assert!(app.query.is_empty());
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.mode, Mode::Menu);
    }

    #[test]
    fn mouse_selection_helpers_stay_in_bounds() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        assert!(app.select_row(2));
        assert_eq!(app.sel, 2);
        assert!(!app.select_row(10_000));
        assert_eq!(app.sel, 2);
        app.scroll_selection(-100);
        assert_eq!(app.sel, 0);
    }

    #[test]
    fn inserted_commands_skip_the_destructive_confirmation() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        app.emit(Cmd::edit("rm notes.txt"));
        assert!(app.overlay.is_none());
        assert_eq!(app.take_action(), Action::Insert("rm notes.txt".into()));
        app.emit(Cmd::run("rm notes.txt"));
        assert!(matches!(app.overlay, Some(Overlay::Danger(..))));
    }

    #[test]
    fn commands_are_not_prefixed_with_cd_after_the_shell_moved_there() {
        let mut app = App::new(Config::default(), std::env::current_dir().unwrap());
        app.cfg.safety.confirm_destructive = false;
        let cwd = std::env::temp_dir();
        app.follow_shell_cwd(cwd.clone());
        assert_eq!(app.start_cwd, cwd);
        app.emit(Cmd::run("ls"));
        assert_eq!(app.take_action(), Action::Run("ls".into()));
    }

    #[test]
    fn images_open_with_system_viewer_instead_of_editor() {
        let app = App::new(Config::default(), std::env::current_dir().unwrap());
        let img = app.path_action("photo.jpg".into(), app.cwd.join("photo.jpg"), false, "vi");
        match img.out {
            Outcome::Emit(c) => assert!(!c.text.starts_with("vi ")),
            Outcome::Goto(Mode::Actions(_)) => {}
            other => panic!("unexpected outcome: {other:?}"),
        }
        let txt = app.path_action("notes.txt".into(), app.cwd.join("notes.txt"), false, "vi");
        assert!(matches!(txt.out, Outcome::Emit(c) if c.text == "vi notes.txt"));
    }
}
