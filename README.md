<div align="center">

# tman

**A persistent terminal session manager with an interactive navigation HUD.**

[![Rust](https://img.shields.io/badge/rust-2021_edition-orange.svg)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-macOS%20arm64%20%7C%20x86__64-lightgrey.svg)](https://github.com/IamShreshth/Tman)
[![Shell](https://img.shields.io/badge/shell-zsh-green.svg)](https://github.com/IamShreshth/Tman)
[![Dependencies](https://img.shields.io/badge/dependencies-zero_runtime-brightgreen.svg)](docs/requirements.txt)
[![Repository views](https://visitor-badge.laobi.icu/badge?page_id=IamShreshth.Tman&left_text=Views)](https://github.com/IamShreshth/Tman/graphs/traffic)

<br/>

<img src="docs/preview.png" alt="tman interface preview" width="850">

</div>

`tman` launches a **persistent shell session** side-by-side with an interactive navigation HUD in a single terminal window.  
The shell tab is a real, fully-featured shell (zsh, bash or fish) — you can run `vim`, `htop`, `fzf`, `less`, or any other program in it, and tman stays out of the way.  Anything you pick in the HUD runs **in that shell, without closing tman**. Press the toggle key (`Ctrl+Space` on Linux, `Shift+S` on macOS) to flip focus between the shell and the HUD.

> **Legacy `--overlay` mode** — if you just want the old-style ephemeral popup overlay that exits and runs a command, pass `--overlay`:  
> `tman --overlay`  
> This is kept for scripts and keybindings that depended on the original behaviour.

---

## Quick Start

### 1. Install
```bash
curl -fsSL https://raw.githubusercontent.com/IamShreshth/Tman/main/files/install.sh | bash
```

### 2. Activate
```bash
source ~/.zshrc    # zsh (macOS default)
source ~/.bashrc   # bash (most Linux distros)
```

### 3. Launch
```bash
tman        # persistent session (default)
tman --overlay   # legacy ephemeral overlay
```

---

## macOS Installation (Apple Silicon & Intel)

### Option 1: Single-Step Installer (Recommended)
Automatically detects Apple Silicon (`arm64`) or Intel (`x86_64`), installs `tman`, signs the binary (`codesign`) so Gatekeeper never prompts, and configures `~/.zshrc`:

```bash
curl -fsSL https://raw.githubusercontent.com/IamShreshth/Tman/main/files/install.sh | bash
source ~/.zshrc
```

### Option 2: Homebrew + Cargo (Build from Source)
```bash
# 1. Ensure Xcode Command Line Tools & Rust are installed
xcode-select --install 2>/dev/null || true
brew install rust   # OR: curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# 2. Install tman via Cargo
cargo install --git https://github.com/IamShreshth/Tman.git --locked

# 3. Activate in zsh (zsh is the default shell on macOS):
echo 'eval "$(tman init zsh)"' >> ~/.zshrc && source ~/.zshrc
```

> **macOS notes:**
> - `pbcopy` (clipboard) and `open` (Finder / default app opener) work out of the box — no extra packages needed.
> - **Terminal.app users:** go to *Preferences → Profiles → Keyboard* and enable **"Use Option as Meta key"** so that `Alt`-based shortcuts reach tman correctly.
> - **Ctrl+Space** sends a null byte on some macOS terminals. If you want to use `ctrl+space` as the toggle key, configure an alternative in `~/.config/tman/config.toml` (e.g. `toggle_key = "shift+s"` or `toggle_key = "alt+space"`).

---

## Linux Support

The persistent session works on Linux with **bash**, **zsh** or **fish**:

```bash
eval "$(tman init bash)"   # in ~/.bashrc (installer does this for you)
tman                       # shell + HUD, toggle focus with Ctrl+Space
```

See [docs/linux.md](docs/linux.md) for clipboard and distro notes.

---

## How It Works

```
┌──────────────────────────────────────────────────┐
│  tman · NAV    ~/projects/myapp   ⎇ main +2 ~1  │  ← header
├──────────────────────────────────────────────────│
│  1 zsh                                           │  ← tab bar
├─────────────────────────┬────────────────────────│
│                         │  HUD · FOCUS           │
│   real zsh shell        │  ▸ Navigate            │
│   (vim, htop, fzf…)     │  * Bookmarks           │
│                         │  ↺ History             │
│                         │  ⌕ Search              │
│                         │  ⎇ Git                 │
│                         │  ▶ Run                 │
│                         │  ? Explain             │
├─────────────────────────┴────────────────────────│
│  ^Space Switch  h HUD  v Copy  Ctrl+T New tab  … │  ← footer
└──────────────────────────────────────────────────┘
```

- **Left pane** — a real embedded shell (your `$SHELL`: zsh, bash or fish) via PTY. Full alt-screen, mouse, truecolor support.
- **Right pane (HUD)** — the interactive nav/action panel.
- Press the **toggle key** (`Ctrl+Space` on Linux, `Shift+S` on macOS) to move keyboard focus between panes.
- Press `h` (HUD focused) to hide/show the HUD and give the shell the full width; the toggle key brings it back.
- Click `◧ hide shell` in the tab bar to hide/show the shell pane, and drag the divider between panes with your mouse to resize the split.

---

## Keyboard Controls

### Global (always active)

| Key | Action |
| :--- | :--- |
| `Ctrl+Space` (Linux) / `Shift+S` (macOS) *(default toggle key)* | Switch keyboard focus between Shell and HUD |
| `h` *(HUD focus)* | Hide / show the HUD panel |
| `Ctrl+T` | Open a new shell tab |
| `Ctrl+W` | Close the current shell tab (asks first if a program is still running in it) |
| `Ctrl+←` / `Ctrl+→` | Switch between shell tabs (NAV focus only) |
| Mouse | Click a tab to switch to it · click `◧ hide shell` to hide/show the shell · drag the split divider to resize · click a HUD item to select it, click again to open it · scroll the HUD list · click the shell to focus it |

### Shell focus (`SHELL` mode)

| Key | Action |
| :--- | :--- |
| All keys | Forwarded verbatim to the embedded shell |
| `PageUp` / `PageDown` | Scroll the shell's scrollback buffer (at prompt only) |

### HUD focus (`NAV` mode)

| Key | Context | Action |
| :--- | :--- | :--- |
| `↑` / `↓` or `j` / `k` | Navigation | Move cursor |
| `Enter` | Any view | Execute selected action / `cd` into folder |
| `→` | File browser | Open highlighted directory |
| `←` / `Backspace` | Submenus | Go to parent directory / previous view |
| `b` | Menu / Files | Bookmark current or highlighted directory |
| `Ctrl+G` | History / Run / Pinned Cmd | Pin or unpin the highlighted command |
| `d` or `x` | Bookmarks | Delete highlighted bookmark |
| `Space` | Git changed files | Stage / unstage file |
| `Q` | File browser | `cd` shell into browsed directory |
| `Tab` | Browser / Runners | Open file action menu |
| `/` | Lists | Fuzzy-search filter |
| `.` | File browser | Toggle hidden dotfiles |
| `m` | Submenus | Return to main menu |
| `C` | Any (NAV) | `cd` shell to the HUD's current directory |
| `v` | Any (NAV) | Enter copy mode (select & yank lines from shell) |
| `Esc` | Any view | Clear search / close modal / go back one level; at the main menu, focus the shell (never quits the session) |
| `Ctrl+C` | Any view | Focus the shell (does not quit, so running programs survive) |
| `q` / `Ctrl+D` | Any view | Quit tman (asks first if a tab is still running something). Your terminal ends up in the embedded shell's folder |

### Pinned commands

Find a command in **History** or **Run**, highlight it, and press `Ctrl+G`. Open **Pinned Cmd** from the main menu to find it; `Enter` runs it and `Tab` puts it in the shell for editing. Press `Ctrl+G` again on the command to unpin it. For example, run `du -h --max-depth=1 | sort -h` once, then pin it from History to reuse it in other directories.

In **Pinned Cmd**, press `d` on a command to add or edit a short description. Press `Enter` to save it or `Esc` to cancel.

Pins are stored separately from directory bookmarks in `~/.config/tman/pinned-commands.json` (or under `$XDG_CONFIG_HOME/tman`). Commands run in the current directory unless the saved command itself changes directory; some discovered project commands include a `cd` to the project root. Pins are stored as plain text, so avoid pinning commands containing secrets.

### Explain (plain-English command help)

Man pages are thorough but hard to read. **Menu → Explain** gives you the short version:

- Type a command name (`tar`, `chmod`, `rsync`, `systemctl`, …) to see **what it does in everyday words** plus its most common uses.
- `Enter` lists the examples; `Enter` on one puts it **in your shell's prompt for editing**. Nothing runs until you press Enter in the shell.
- Around 60 everyday commands are built in (ls, grep, find, tar, chmod, ssh, git, dnf, apt, systemctl, …). For anything else, tman shows [`tldr`](https://tldr.sh) if it's installed, otherwise the one-line `whatis` summary, and offers `--help` or the full `man` page.

### Copy mode (`COPY` mode)

| Key | Action |
| :--- | :--- |
| `↑` / `↓` | Move cursor line |
| `v` | Set anchor (start of selection) |
| `y` | Copy selected lines to the clipboard (`pbcopy`, `wl-copy`, `xclip` or `xsel`) |
| `PageUp` / `PageDown` | Scroll the shell's scrollback buffer |
| `Esc` / `q` | Exit copy mode |

> **macOS Ctrl+Space note:** macOS binds `Ctrl+Space` to "switch input source", so the macOS default stays `Shift+S`. Note that `Shift+S` then can't be typed as a capital `S` in the shell; to avoid that, disable the macOS shortcut and set `toggle_key = "ctrl+space"`, or pick `"alt+space"` / `"f12"`.
>
> **Terminal.app Option/Alt note:** In *Preferences → Profiles → Keyboard*, enable **"Use Option as Meta key"** to send `Alt+…` sequences that tman and embedded CLI tools expect.

---

## `--overlay` Mode

The `--overlay` flag runs tman in the original single-panel overlay style — it takes over the terminal, you pick an action, and tman exits cleanly returning the command to your shell to execute:

```bash
tman --overlay
```

This mode works on **any POSIX shell** (bash, fish, zsh) and **any OS** where the binary runs. Use it for:
- Shell keybindings that need a quick popup (e.g. bind tman to a hotkey in your shell config)
- Shells other than zsh, bash or fish
- Scripts that need a one-shot action picker

---

## Configuration

Config file location: `~/.config/tman/config.toml`  
Print the path: `tman config-path`  
Print defaults: `tman default-config`

```toml
bookmarks = []

[ui]
animations = true       # slide-in context panel
preview = true          # preview pane inside HUD
show_hidden = false
accent = "cyan"         # cyan|blue|green|magenta|yellow|red|orange|purple|pink|peach|teal|white|#hex

[shell]
editor = ""             # empty = $VISUAL / $EDITOR / vi
# toggle_key = "ctrl+space"  # switch between shell and HUD focus
                             # default: "ctrl+space" (Linux), "shift+s" (macOS)
                             # examples: "alt+space" | "ctrl+backslash" | "f12"
cd_on_quit = true       # quitting tman leaves your terminal in the embedded shell's folder

[safety]
confirm_destructive = true
```

---

## Capabilities

- **Persistent shell session**: a real zsh/bash/fish process runs inside tman; your history, aliases, and functions are all there, and HUD actions run in it without exiting.
- **Full alt-screen support**: `vim`, `htop`, `fzf`, `less`, and any TUI app works correctly in the shell pane.
- **Truecolor & 256-colour fallback**: tman detects `COLORTERM=truecolor` and forwards it to the embedded shell; falls back to xterm-256 palette automatically.
- **Unicode width-aware rendering**: wide CJK characters, emoji, and combining marks display correctly.
- **System telemetry**: battery, CPU load, memory, disk, and Git status in the HUD context panel.
- **Workflow discovery**: auto-detects Rust, Python, Node, Go, Docker, Make, CMake, Just projects and surfaces their runnable targets.
- **Navigation & actions**: fuzzy directory search, bookmark pinning, clipboard export (`pbcopy` / `wl-copy` / `xclip` / `xsel`), and desktop app opening (`open` / `xdg-open`).
- **Robustness**: panic hook + drop guard restore the terminal on every exit path; dead PTY is detected and reported cleanly.

---

## Requirements

| Component | Requirement |
| :--- | :--- |
| **Operating System** | macOS (Apple Silicon arm64 & Intel x86_64), Linux (x86_64 & aarch64) |
| **Shell** | zsh 5.0+, bash 4.4+, or fish 3.0+ (other shells: `--overlay`) |
| **Terminal emulator** | Any that supports xterm-256color; truecolor optional |
| **Build Toolchain** | Rust 1.70+ and Cargo (only when building from source) |

---

## Shell Integration

The shell hook wires up:
- Automatic CWD tracking (HUD follows `cd` commands instantly)
- Prompt-ready detection (so command dispatch waits for the shell)
- Command-finished notification (HUD refreshes git/file state after each command)
- Command-line reporting (commands you run in tman's shell show up in History right away)

For **bash** and **fish**, tman loads these hooks into its own shells automatically (after your normal startup files), so they work even without the line below. The line is still what makes the `tman` command itself `cd` your terminal when you quit. For **zsh**, add the line to get the hooks.

```bash
eval "$(tman init zsh)"     # ~/.zshrc
eval "$(tman init bash)"    # ~/.bashrc
tman init fish | source     # ~/.config/fish/config.fish
```

---

## Installation

### Single-step (recommended)
```bash
curl -fsSL https://raw.githubusercontent.com/IamShreshth/Tman/main/files/install.sh | bash
source ~/.zshrc   # or: source ~/.bashrc
```

### Cargo
```bash
cargo install --git https://github.com/IamShreshth/Tman.git --locked
echo 'eval "$(tman init zsh)"' >> ~/.zshrc && source ~/.zshrc
```

### Build from source
```bash
git clone https://github.com/IamShreshth/Tman.git
cd Tman
./files/install.sh
```

---

## Uninstallation

```bash
rm -f ~/.local/bin/tman ~/.cargo/bin/tman
rm -rf ~/.config/tman
```

Remove the `eval "$(tman init …)"` line from your `~/.zshrc` / `~/.bashrc` (or the `tman init fish` line from your fish config).

---

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for development setup and pull request guidelines.

---

## License

Licensed under the [MIT License](LICENSE).
