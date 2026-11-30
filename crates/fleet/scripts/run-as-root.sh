# Prepended to POSIX worker scripts. Uses non-interactive sudo when the host
# allows it, otherwise the sudo password supplied for this one operation.
# Closes fd 9 (worker mutation.lock) before exec so detached service helpers
# started through sudo cannot retain the lock after the worker script exits.
run_as_root() {
  if ( exec 9<&-; exec sudo -n true ) 2>/dev/null; then
    ( exec 9<&-; exec sudo -n "$@" )
  elif [ -n "${RF_SUDO_PASSWORD:-}" ]; then
    printf '%s\n' "$RF_SUDO_PASSWORD" | ( exec 9<&-; exec sudo -S -p '' "$@" )
  else
    echo "non-interactive sudo is unavailable; enter the sudo password for this operation" >&2
    return 1
  fi
}
