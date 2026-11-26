#!/usr/bin/env bash
# A SHA-256 repository (git init --object-format=sha256) through the helper: push, clone, fsck.
#   scripts/sha256-e2e.sh [http://127.0.0.1:7878] [repo]
set -euo pipefail
BASE="${1:-http://127.0.0.1:7878}"; REPO="${2:-docs}"
URL="mero://${BASE#http://}/$REPO"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
W="$(mktemp -d)"; trap 'rm -rf "$W"' EXIT
mkdir -p "$W/bin"; ln -s "$HERE/helper/git_remote_mero.py" "$W/bin/git-remote-mero"
export PATH="$W/bin:$PATH" MERO_NO_CREDENTIAL_HELPER=1 MERO_TOKEN=bob GIT_TERMINAL_PROMPT=0
export GIT_AUTHOR_NAME=bob GIT_AUTHOR_EMAIL=bob@example.com GIT_COMMITTER_NAME=bob GIT_COMMITTER_EMAIL=bob@example.com
pass() { printf '  \033[32mok\033[0m  %s\n' "$*"; }
fail() { printf '  \033[31mFAIL\033[0m %s\n' "$*"; exit 1; }
git init -q -b main --object-format=sha256 "$W/a" && cd "$W/a"
printf '# Docs\n\nWritten in a SHA-256 repository.\n' > README.md && mkdir guide && echo "Step one" > guide/start.md
git add -A && git commit -qm "Start the docs"
echo "Step two" >> guide/start.md && git commit -qam "Add step two"
[ "$(git rev-parse HEAD | wc -c)" = 65 ] && pass "a SHA-256 repository (64-digit ids)" || fail "not sha256"
git remote add origin "$URL" && git push -q origin main 2>/dev/null && pass "push" || fail "push"
git clone -q "$URL" "$W/b" 2>/dev/null && pass "clone" || fail "clone"
[ "$(git -C "$W/b" rev-parse --show-object-format)" = sha256 ] && pass "the clone is SHA-256 too" || fail "format: $(git -C "$W/b" rev-parse --show-object-format)"
[ "$(git -C "$W/b" rev-parse HEAD)" = "$(git rev-parse HEAD)" ] && git -C "$W/b" fsck --no-dangling --no-progress && pass "same head, fsck clean" || fail "clone differs"
echo "all passed"
