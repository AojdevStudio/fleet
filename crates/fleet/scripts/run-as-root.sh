# Prepended to POSIX worker scripts. Uses non-interactive sudo when the host
# allows it, otherwise the sudo password supplied for this one operation.
# Runs sudo through _rf_run_elevated (when available) so fd 9 (worker mutation.lock)
# is closed in detached service helpers while the worker stays alive across SIGHUP
# and waits for sudo to reap the elevated command (never SIGKILLing the sudo frontend)
# before releasing mutation.lock on TERM/INT.
run_as_root() {
  if ( exec 9<&-; exec sudo -n true ) 2>/dev/null; then
    if declare -F _rf_run_elevated >/dev/null 2>&1; then
      _rf_run_elevated sudo -n "$@"
    else
      ( exec 9<&-; exec sudo -n "$@" )
    fi
  elif [ -n "${RF_SUDO_PASSWORD:-}" ]; then
    if declare -F _rf_run_elevated >/dev/null 2>&1; then
      _rf_run_elevated sudo -S -p '' "$@" < <(exec 9<&-; printf '%s\n' "$RF_SUDO_PASSWORD")
    else
      printf '%s\n' "$RF_SUDO_PASSWORD" | ( exec 9<&-; exec sudo -S -p '' "$@" )
    fi
  else
    echo "non-interactive sudo is unavailable; enter the sudo password for this operation" >&2
    return 1
  fi
}
