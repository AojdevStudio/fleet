# Read-only: which Cirro records UI proof here. One row: `ok <version>`, `missing`, `timeout`
# or `failed <exit code> <output>`. An SSH session has no login PATH, so look in the usual
# install folders too. `cirro --version` is stopped after 5 seconds, so a hung binary can't
# hold up the rest of the check.
cirro_row() { printf 'RFM\tcirro\t%s\n' "$(printf '%s' "$1" | tr '\t\r\n' '   ' | cut -c 1-300)"; }
cirro="$(command -v cirro 2>/dev/null)"
if [ -z "$cirro" ]; then
  for candidate in "$HOME/.local/bin/cirro" /opt/homebrew/bin/cirro /usr/local/bin/cirro "$HOME/.cargo/bin/cirro"; do
    if [ -f "$candidate" ] && [ -x "$candidate" ]; then cirro="$candidate"; break; fi
  done
fi
if [ -z "$cirro" ]; then
  cirro_row missing
else
  # The watcher's output goes to /dev/null, so the substitution ends when cirro's output closes.
  # After 5 seconds it stops cirro, then the children it listed, so a wrapper can't turn a hang
  # into an ordinary failure and a child can't hold the output open. KILL follows a second later
  # for a program that ignores TERM. The watcher reaps its own sleep when it is stopped. A
  # timeout is read from the elapsed time, because a stopped program's exit code varies.
  cirro_out="$(
    cirro_start=$(date +%s)
    "$cirro" --version </dev/null 2>&1 &
    cirro_pid=$!
    (
      trap 'kill "$cirro_sleep"; exit 0' TERM
      sleep 5 &
      cirro_sleep=$!
      wait "$cirro_sleep"
      cirro_kids="$(pgrep -P "$cirro_pid")"
      kill -TERM "$cirro_pid" $cirro_kids
      sleep 1
      kill -KILL "$cirro_pid" $cirro_kids
    ) </dev/null >/dev/null 2>&1 &
    cirro_watch=$!
    wait "$cirro_pid" 2>/dev/null
    cirro_rc=$?
    kill "$cirro_watch" 2>/dev/null
    if [ $(($(date +%s) - cirro_start)) -ge 5 ]; then cirro_rc=timeout; fi
    printf '\n%s' "$cirro_rc"
  )"
  cirro_rc="${cirro_out##*
}"
  cirro_out="${cirro_out%
*}"
  case "$cirro_rc" in
    0) cirro_row "ok $cirro_out" ;;
    timeout) cirro_row timeout ;;
    *) cirro_row "failed $cirro_rc $cirro_out" ;;
  esac
fi
