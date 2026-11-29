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
        "bash" => Some(r#"# tman bash integration: eval "$(tman init bash)"
tman() {
  if [[ $# -eq 0 || "$1" == "ui" ]]; then
    local hist out mode cmd
    hist=$(mktemp "${TMPDIR:-/tmp}/tman.XXXXXX") || return
    history -a; HISTTIMEFORMAT= history | sed 's/^ *[0-9]* *//' > "$hist"
    out=$(TMAN_HISTORY_FILE="$hist" command tman --overlay)
    rm -f "$hist"
    if [[ -n $out ]]; then
      cmd=${out#*:}
      eval "$cmd"
    fi
  else
    command tman "$@"
  fi
}"#.into()),
        "fish" => Some(r#"# tman fish integration: tman init fish | source
function tman
  if test (count $argv) -eq 0; or test "$argv[1]" = "ui"
    set -l hist (mktemp (set -q TMPDIR; and echo $TMPDIR; or echo /tmp)/tman.XXXXXX); or return
    builtin history > "$hist" 2>/dev/null
    set -l out (TMAN_HISTORY_FILE="$hist" command tman --overlay)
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
end"#.into()),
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
        assert!(bash.contains("command tman --overlay"));
        assert!(!bash.contains("_tman_osc_"));
        assert!(bash.contains("eval \"$cmd\""));
        assert!(fish.contains("function tman"));
        assert!(fish.contains("command tman --overlay"));
        assert!(!fish.contains("_tman_osc_"));
        assert!(fish.contains("commandline -r -- \"$cmd\""));
        assert!(!zsh.contains("bindkey"));
        assert!(!bash.contains("bind -x"));
        assert!(!fish.contains("\nbind "));
        assert!(script("csh").is_none());
    }
}
