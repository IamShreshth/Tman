const BASH_HOOKS: &str = r#"# Inside a tman session, report cwd / prompt / command line / status so the HUD can follow the
# shell. Safe to load twice (tman injects it, and ~/.bashrc may eval it too): the newest definitions
# win and nothing is registered twice.
if [[ -n ${TMAN_SESSION:-} ]]; then
  _tman_osc_precmd() {
    local exit_status=$?
    local uri_path=${PWD//\%/%25}
    uri_path=${uri_path// /%20}
    printf '\e]7;file://%s\a' "$uri_path"
    printf '\e]133;D;%d\a' "$exit_status"
    printf '\e]133;A\a'
    _tman_last_hist=$(HISTTIMEFORMAT= builtin history 1)
    return "$exit_status"
  }
  # Runs (in a subshell, via PS0) right before each command: report the line just entered so the
  # HUD's History includes it. Skipped when history didn't change (e.g. HISTCONTROL=ignorespace).
  _tman_osc_cmdline() {
    local line
    line=$(HISTTIMEFORMAT= builtin history 1)
    [[ -z $line || $line == "$_tman_last_hist" ]] && return
    line=${line#*[0-9]  }
    printf '\e]633;E;%s\a' "${line//[[:cntrl:]]/ }"
  }
  if [[ "$(declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]]; then
    [[ " ${PROMPT_COMMAND[*]} " == *" _tman_osc_precmd "* ]] \
      || PROMPT_COMMAND=(_tman_osc_precmd "${PROMPT_COMMAND[@]}")
  else
    [[ ";${PROMPT_COMMAND:-};" == *";_tman_osc_precmd;"* ]] \
      || PROMPT_COMMAND="_tman_osc_precmd${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
  fi
  PS0=${PS0:-}
  PS0=${PS0//$'\e]133;B\a'/}
  PS0=${PS0//'$(_tman_osc_cmdline)'/}
  PS0=$'\e]133;B\a''$(_tman_osc_cmdline)'"$PS0"
fi
"#;

const BASH_WRAPPER: &str = r#"tman() {
  if [[ $# -eq 0 || "$1" == "ui" || "$1" == "--overlay" ]]; then
    local hist out mode cmd
    hist=$(mktemp "${TMPDIR:-/tmp}/tman.XXXXXX") || return
    history -a; HISTTIMEFORMAT= history | sed 's/^ *[0-9]* *//' > "$hist"
    if [[ "$1" == "--overlay" ]]; then
      out=$(TMAN_HISTORY_FILE="$hist" command tman --overlay)
    else
      out=$(TMAN_HISTORY_FILE="$hist" command tman ui)
    fi
    rm -f "$hist"
    if [[ -n $out ]]; then
      mode=${out%%:*}
      cmd=${out#*:}
      if [[ $mode == x ]]; then
        eval "$cmd"
      else
        # bash cannot pre-fill the prompt from a function: keep it one Up-arrow away instead of running it.
        history -s -- "$cmd"
        printf 'tman: press \xe2\x86\x91 to edit: %s\n' "$cmd"
      fi
    fi
  else
    command tman "$@"
  fi
}"#;

const FISH_HOOKS: &str = r#"# Inside a tman session, report cwd / prompt / command line / status so the HUD can follow the
# shell. Safe to load twice: redefining the functions replaces the old handlers.
if set -q TMAN_SESSION
  function _tman_osc_prompt --on-event fish_prompt
    set -l exit_status $status
    set -l uri_path (string replace -a '%' '%25' -- $PWD | string replace -a ' ' '%20')
    printf '\e]7;file://%s\a' $uri_path
    printf '\e]133;D;%d\a' $exit_status
    printf '\e]133;A\a'
  end
  function _tman_osc_preexec --on-event fish_preexec
    printf '\e]633;E;%s\a' (string replace -ra '[[:cntrl:]]' ' ' -- $argv[1])
    printf '\e]133;B\a'
  end
end
"#;

const FISH_WRAPPER: &str = r#"function tman
  if test (count $argv) -eq 0; or test "$argv[1]" = "ui"; or test "$argv[1]" = "--overlay"
    set -l hist (mktemp (set -q TMPDIR; and echo $TMPDIR; or echo /tmp)/tman.XXXXXX); or return
    builtin history > "$hist" 2>/dev/null
    set -l out
    if test (count $argv) -gt 0; and test "$argv[1]" = "--overlay"
      set out (TMAN_HISTORY_FILE="$hist" command tman --overlay)
    else
      set out (TMAN_HISTORY_FILE="$hist" command tman ui)
    end
    rm -f "$hist"
    if test -n "$out"
      set -l mode (string split -m 1 : -- "$out")[1]
      set -l cmd (string split -m 1 : -- "$out")[2]
      if test "$mode" = "x"
        eval "$cmd"
      else
        commandline -r -- "$cmd"
      end
    end
  else
    command tman $argv
  end
end"#;

/// Prompt hooks only (no `tman` wrapper), which tman injects into the bash/fish shells it starts,
/// so cwd tracking, prompt detection and History work even without `tman init` in the rc file.
pub fn session_hooks(shell: &str) -> Option<&'static str> {
    match shell {
        "bash" => Some(BASH_HOOKS),
        "fish" => Some(FISH_HOOKS),
        _ => None,
    }
}

pub fn script(shell: &str) -> Option<String> {
    match shell {
        "zsh" => Some(r#"# tman zsh integration: eval "$(tman init zsh)"
autoload -Uz add-zsh-hook
_tman_osc_precmd() {
  local exit_status=$?
  local uri_path=${PWD//\%/%25}
  uri_path=${uri_path// /%20}
  printf '\e]7;file://%s\a' "$uri_path"
  printf '\e]133;D;%d\a' "$exit_status"
  printf '\e]133;A\a'
}
_tman_osc_preexec() {
  # Inside a tman session, also report the command line so the HUD's History includes it.
  [[ -n ${TMAN_SESSION:-} ]] && printf '\e]633;E;%s\a' "${1//[[:cntrl:]]/ }"
  printf '\e]133;B\a'
}
add-zsh-hook precmd _tman_osc_precmd
add-zsh-hook preexec _tman_osc_preexec
precmd_functions=(_tman_osc_precmd ${precmd_functions:#_tman_osc_precmd})
preexec_functions=(_tman_osc_preexec ${preexec_functions:#_tman_osc_preexec})
tman() {
  if [[ $# -eq 0 ]] || [[ "$1" == "ui" || "$1" == "--overlay" ]]; then
    local hist out mode cmd
    hist=$(mktemp "${TMPDIR:-/tmp}/tman.XXXXXX") || return
    fc -ln 1 > "$hist" 2>/dev/null
    if [[ $# -gt 0 ]] && [[ "$1" == "--overlay" ]]; then
      out=$(TMAN_HISTORY_FILE="$hist" command tman --overlay)
    else
      out=$(TMAN_HISTORY_FILE="$hist" command tman ui)
    fi
    rm -f "$hist"
    if [[ -n $out ]]; then
      mode=${out%%:*}
      cmd=${out#*:}
      if [[ $mode == x ]]; then
        eval "$cmd"
      else
        print -z "$cmd"
      fi
    fi
  else
    command tman "$@"
  fi
}"#.into()),
        "bash" => Some(format!("# tman bash integration: eval \"$(tman init bash)\"\n{BASH_HOOKS}{BASH_WRAPPER}")),
        "fish" => Some(format!("# tman fish integration: tman init fish | source\n{FISH_HOOKS}{FISH_WRAPPER}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_command_integration_without_keybindings() {
        let zsh = script("zsh").unwrap();
        let bash = script("bash").unwrap();
        let fish = script("fish").unwrap();

        assert!(zsh.contains("tman()"));
        assert!(zsh.contains("print -z"));
        assert!(zsh.contains("command tman --overlay"));
        assert!(zsh.contains("add-zsh-hook precmd _tman_osc_precmd"));
        assert!(zsh.contains("add-zsh-hook preexec _tman_osc_preexec"));
        assert!(zsh.contains(r"printf '\e]7;file://%s\a'"));
        assert!(zsh.contains(r"printf '\e]133;D;%d\a'"));
        assert!(zsh.contains(r"printf '\e]133;A\a'"));
        assert!(zsh.contains(r"printf '\e]133;B\a'"));
        assert!(bash.contains("tman()"));
        assert!(bash.contains("command tman ui"));
        assert!(bash.contains("command tman --overlay"));
        assert!(bash.contains("_tman_osc_precmd"));
        assert!(bash.contains(r"PS0=$'\e]133;B\a''$(_tman_osc_cmdline)'"));
        assert!(zsh.contains(r"printf '\e]633;E;%s\a'"));
        assert!(fish.contains(r"printf '\e]633;E;%s\a'"));
        assert!(bash.contains("eval \"$cmd\""));
        assert!(bash.contains("history -s -- \"$cmd\""));
        assert!(fish.contains("function tman"));
        assert!(fish.contains("command tman ui"));
        assert!(fish.contains("command tman --overlay"));
        assert!(fish.contains("--on-event fish_prompt"));
        assert!(fish.contains("--on-event fish_preexec"));
        assert!(fish.contains("commandline -r -- \"$cmd\""));
        assert!(!zsh.contains("bindkey"));
        assert!(!bash.contains("bind -x"));
        assert!(!fish.contains("\nbind "));
        assert!(script("csh").is_none());
    }
}
