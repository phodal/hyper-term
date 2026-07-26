# Hyper Term authenticated human-shell ledger integration (zsh).
# Source this file from ~/.zshrc. The daemon injects a one-session token only
# for OpenRecordedUserShell; consume it before the first user command so child
# processes cannot inherit the credential.
if [[ -o interactive && -n ${HYPER_TERM_SHELL_TOKEN:-} ]]; then
  typeset -gr _HYPER_TERM_LEDGER_TOKEN="$HYPER_TERM_SHELL_TOKEN"
  unset HYPER_TERM_SHELL_TOKEN HYPER_TERM_SHELL_RECORDING
  typeset -gi _HYPER_TERM_LEDGER_SEQUENCE=0
  typeset -gi _HYPER_TERM_LEDGER_ACTIVE=0
  typeset -g _HYPER_TERM_LEDGER_STARTED_MS=0

  autoload -Uz add-zsh-hook

  _hyper_term_b64() {
    print -rn -- "$1" | base64 | tr -d '\r\n'
  }

  _hyper_term_sign() {
    print -rn -- "$1" | openssl dgst -sha256 -hmac "$_HYPER_TERM_LEDGER_TOKEN" | sed 's/^.*= //'
  }

  _hyper_term_preexec() {
    _HYPER_TERM_LEDGER_SEQUENCE=$((_HYPER_TERM_LEDGER_SEQUENCE + 1))
    _HYPER_TERM_LEDGER_STARTED_MS="$(date +%s)000"
    _HYPER_TERM_LEDGER_ACTIVE=1
    local cwd_b64="$(_hyper_term_b64 "$PWD")"
    local command_b64="$(_hyper_term_b64 "$1")"
    local payload="start;${_HYPER_TERM_LEDGER_SEQUENCE};${_HYPER_TERM_LEDGER_STARTED_MS};${cwd_b64};${command_b64}"
    local signature="$(_hyper_term_sign "$payload")"
    print -rn -- "\e]633;HT;${signature};${payload}\a"
  }

  _hyper_term_precmd() {
    local command_status=$?
    if (( _HYPER_TERM_LEDGER_ACTIVE )); then
      local finished_ms="$(date +%s)000"
      local payload="end;${_HYPER_TERM_LEDGER_SEQUENCE};${finished_ms};${command_status}"
      local signature="$(_hyper_term_sign "$payload")"
      print -rn -- "\e]633;HT;${signature};${payload}\a"
      _HYPER_TERM_LEDGER_ACTIVE=0
    fi
    return $command_status
  }

  add-zsh-hook preexec _hyper_term_preexec
  add-zsh-hook precmd _hyper_term_precmd
fi
