# Hyper Term authenticated human-shell ledger integration (bash).
# Source this file from ~/.bashrc. The credential is made shell-local and
# removed from the exported environment before the first user command.
if [[ $- == *i* && -n ${HYPER_TERM_SHELL_TOKEN:-} ]]; then
  readonly _HYPER_TERM_LEDGER_TOKEN="$HYPER_TERM_SHELL_TOKEN"
  unset HYPER_TERM_SHELL_TOKEN HYPER_TERM_SHELL_RECORDING
  _HYPER_TERM_LEDGER_SEQUENCE=0
  _HYPER_TERM_LEDGER_ACTIVE=0
  _HYPER_TERM_LEDGER_IN_HOOK=0

  _hyper_term_b64() {
    printf '%s' "$1" | base64 | tr -d '\r\n'
  }

  _hyper_term_sign() {
    printf '%s' "$1" | openssl dgst -sha256 -hmac "$_HYPER_TERM_LEDGER_TOKEN" | sed 's/^.*= //'
  }

  _hyper_term_debug() {
    [[ $_HYPER_TERM_LEDGER_IN_HOOK == 1 ]] && return
    [[ $BASH_COMMAND == _hyper_term_* ]] && return
    [[ $_HYPER_TERM_LEDGER_ACTIVE == 1 ]] && return
    _HYPER_TERM_LEDGER_IN_HOOK=1
    _HYPER_TERM_LEDGER_SEQUENCE=$((_HYPER_TERM_LEDGER_SEQUENCE + 1))
    _HYPER_TERM_LEDGER_STARTED_MS="$(date +%s)000"
    _HYPER_TERM_LEDGER_ACTIVE=1
    local cwd_b64 command_b64
    cwd_b64="$(_hyper_term_b64 "$PWD")"
    command_b64="$(_hyper_term_b64 "$BASH_COMMAND")"
    local payload="start;${_HYPER_TERM_LEDGER_SEQUENCE};${_HYPER_TERM_LEDGER_STARTED_MS};${cwd_b64};${command_b64}"
    local signature="$(_hyper_term_sign "$payload")"
    printf '\033]633;HT;%s;%s\a' "$signature" "$payload"
    _HYPER_TERM_LEDGER_IN_HOOK=0
  }

  _hyper_term_prompt() {
    local command_status=$?
    [[ $_HYPER_TERM_LEDGER_ACTIVE != 1 ]] && return $command_status
    _HYPER_TERM_LEDGER_IN_HOOK=1
    local finished_ms="$(date +%s)000"
    local payload="end;${_HYPER_TERM_LEDGER_SEQUENCE};${finished_ms};${command_status}"
    local signature="$(_hyper_term_sign "$payload")"
    printf '\033]633;HT;%s;%s\a' "$signature" "$payload"
    _HYPER_TERM_LEDGER_ACTIVE=0
    _HYPER_TERM_LEDGER_IN_HOOK=0
    return $command_status
  }

  trap '_hyper_term_debug' DEBUG
  PROMPT_COMMAND="_hyper_term_prompt${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
fi
