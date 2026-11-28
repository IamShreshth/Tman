pub fn script(shell: &str) -> Option<String> {
    match shell {
        "zsh" => Some(r#"# tman zsh integration: eval "$(tman init zsh)"
tman() {
  if [[ $# -eq 0 || "$1" == "ui" ]]; then
    local hist out mode cmd
    hist=$(mktemp "${TMPDIR:-/tmp}/tman.XXXXXX") || return
    fc -ln 1 > "$hist" 2>/dev/null
    out=$(TMAN_HISTORY_FILE="$hist" command tman ui)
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
    out=$(TMAN_HISTORY_FILE="$hist" command tman ui)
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
    set -l out (TMAN_HISTORY_FILE="$hist" command tman ui)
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
        assert!(bash.contains("tman()"));
        assert!(bash.contains("eval \"$cmd\""));
        assert!(fish.contains("function tman"));
        assert!(fish.contains("commandline -r -- \"$cmd\""));
        assert!(!zsh.contains("bindkey"));
        assert!(!bash.contains("bind -x"));
        assert!(!fish.contains("\nbind "));
        assert!(script("csh").is_none());
    }
}
