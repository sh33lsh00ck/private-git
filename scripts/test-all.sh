#!/usr/bin/env bash
# Every test of the prototype in one go: the app's tests on the real engine, then the
# end-to-end suites with stock git against fresh devservers (normal and verified), and the
# compute component on the job-node engine when meroctl is on PATH (or MEROCTL is set).
#
#   scripts/test-all.sh            # builds what it needs; the first build takes a while
set -uo pipefail
HERE="$(cd "$(dirname "$0")/.." && pwd)"
DATA="$(mktemp -d)"
PIDS=()
cleanup() { for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done; rm -rf "$DATA"; }
trap cleanup EXIT
FAILED=()
section() { printf '\n\033[1m== %s\033[0m\n' "$*"; }
run() { local name="$1"; shift; section "$name"; if "$@"; then :; else FAILED+=("$name"); fi; }

section "build"
(cd "$HERE/devserver" && cargo build --release -q) || { echo "devserver build failed"; exit 1; }
DS="${CARGO_TARGET_DIR:-$HERE/devserver/target}/release/devserver"

start() { # port, then devserver flags
  local port="$1"; shift
  "$DS" --listen "127.0.0.1:$port" --data "$DATA/$port" "$@" > "$DATA/$port.log" 2>&1 &
  PIDS+=($!)
  for _ in $(seq 1 300); do curl -sf "http://127.0.0.1:$port/dev/repos" >/dev/null && return 0; sleep 1; done
  echo "devserver on $port did not start: $(tail -5 "$DATA/$port.log")"; return 1
}
start 7901 --repo e2e --repo br --repo sh --repo pub || exit 1
start 7902 --verify --repo v1 --repo v2 --repo vbr --repo vsh || exit 1

run "app tests (real engine)" bash -c "cd '$HERE/app' && cargo test -q 2>&1 | grep -E 'test result|FAILED|panicked'; exit \${PIPESTATUS[0]}"
run "end to end: helper"                 "$HERE/scripts/e2e.sh" http://127.0.0.1:7901 e2e
run "end to end: smart-HTTP bridge"      "$HERE/scripts/bridge-e2e.sh" http://127.0.0.1:7901 br
run "end to end: SHA-256"                "$HERE/scripts/sha256-e2e.sh" http://127.0.0.1:7901 sh
run "end to end: private, internal, public" "$HERE/scripts/visibility-e2e.sh" http://127.0.0.1:7901 pub
run "end to end: verified pushes"        "$HERE/scripts/verified-e2e.sh" http://127.0.0.1:7902 v1 v2
run "end to end: bridge, verified"       "$HERE/scripts/bridge-e2e.sh" http://127.0.0.1:7902 vbr
run "end to end: SHA-256, verified"      "$HERE/scripts/sha256-e2e.sh" http://127.0.0.1:7902 vsh
if command -v "${MEROCTL:-meroctl}" >/dev/null 2>&1; then
  run "compute component (job-node engine)" "$HERE/scripts/compute-check.sh"
else
  section "compute component: skipped (no meroctl on PATH; set MEROCTL=/path/to/meroctl)"
fi

echo
if [ ${#FAILED[@]} -eq 0 ]; then printf '\033[32mevery suite passed\033[0m\n'; else printf '\033[31mfailed: %s\033[0m\n' "${FAILED[*]}"; exit 1; fi
