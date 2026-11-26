#!/usr/bin/env bash
# The node's limits, on a real cluster through `meroctl proxy` (see CLUSTER-NOTES.md):
# a push over one blob (several packs), compaction of a repository over one blob (into several
# packs), and a push whose commit metadata is over the node's 512 KiB argument limit.
#
#   scripts/cluster-limits.sh INSTANCE_ID [BOB_PORT CY_PORT]     (a fresh instance; defaults 7972 7973)
set -euo pipefail
INSTANCE="${1:?usage: cluster-limits.sh INSTANCE_ID [BOB_PORT CY_PORT]}"
BOB="mero://127.0.0.1:${2:-7972}/$INSTANCE"; CY="mero://127.0.0.1:${3:-7973}/$INSTANCE"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
BIN="$WORK/bin"; mkdir -p "$BIN"
ln -s "$HERE/helper/git_remote_mero.py" "$BIN/git-remote-mero"
ln -s "$HERE/helper/git_mero.py" "$BIN/git-mero"
unset MERO_TOKEN
export PATH="$BIN:$PATH" MERO_NO_CREDENTIAL_HELPER=1 GIT_TERMINAL_PROMPT=0
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.com GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.com
pass() { printf '  \033[32mok\033[0m  %s\n' "$*"; }
fail() { printf '  \033[31mFAIL\033[0m %s\n' "$*"; [ -s "$WORK/err" ] && sed 's/^/        /' "$WORK/err"; exit 1; }
packs() { git -C "$1" mero settings 2>"$WORK/err" | python3 -c 'import json,sys; print(json.load(sys.stdin)["packs"])'; }
: > "$WORK/err"

cd "$WORK" && git init -q -b main big && cd big && git remote add origin "$BOB"
# One object over a blob: refused before anything is sent (a pack holds an object whole).
head -c $((50 * 1024 * 1024)) /dev/urandom > huge.bin
git add -A && git commit -qm "one 50 MiB file"
if git push -q origin main 2>"$WORK/err"; then fail "a 50 MiB object was accepted"; fi
grep -q "limited to 47 MiB" "$WORK/err" && pass "a single 50 MiB object is refused with the blob limit" || fail "a 50 MiB object"
git update-ref -d refs/heads/main && git rm -q --cached huge.bin && rm huge.bin   # start main over
: > "$WORK/err"
for i in 0 1 2; do head -c $((15 * 1024 * 1024)) /dev/urandom > "blob0$i.bin"; done
git add -A && git commit -qm "45 MiB of noise in three files"
git push -q origin main 2>"$WORK/err" && pass "bob pushes 45 MiB (incompressible) in one push, as several packs" || fail "45 MiB push"
for i in 1 2 3 4 5; do
  head -c $((8 * 1024 * 1024)) /dev/urandom > "blob$i.bin"; git add -A; git commit -qm "8 MiB more ($i)"
  git push -q origin main 2>"$WORK/err" || fail "push $i"
done
before=$(packs .)
pass "five more pushes: $before packs"
out=$(git mero compact 2>"$WORK/err") || fail "compaction of a 90 MiB repository"
after=$(packs .)
[ "$after" -lt "$before" ] && [ "$after" -ge 3 ] && pass "compaction over the blob limit: $before packs -> $after ($out)" || fail "compaction: $before -> $after ($out)"
cd "$WORK" && git clone -q "$CY" fresh 2>"$WORK/err" && git -C fresh fsck --no-progress --no-dangling 2>"$WORK/err" \
  && [ "$(git -C fresh rev-parse HEAD)" = "$(git -C big rev-parse HEAD)" ] && pass "cy clones it after compaction; fsck clean" || fail "clone after compaction"

cd "$WORK/big" && git checkout -q -b many
python3 - <<'EOF' | git fast-import --quiet
import sys
long = "x" * 600  # subjects longer than the 200 characters the app keeps
for i in range(1, 3001):
    msg = f"Commit {i} {long}\n"
    data = f"{i}\n"
    sys.stdout.write(f"commit refs/heads/many\ncommitter T <t@e> {1700000000 + i} +0000\ndata {len(msg)}\n{msg}")
    if i == 1:
        sys.stdout.write("from refs/heads/main^0\n")  # later commits continue the branch
    sys.stdout.write(f"M 644 inline n.txt\ndata {len(data)}\n{data}\n")
EOF
git checkout -q -f many
git push -q origin many 2>"$WORK/err" && pass "bob pushes 3,000 commits with 600-character subjects (over 512 KiB of metadata)" || fail "3,000 commits"
n=$(git mero settings 2>"$WORK/err" | python3 -c 'import json,sys; print(json.load(sys.stdin)["commits"])')
[ "$n" -ge 3006 ] && pass "the app indexed them all ($n commits)" || fail "commit index has $n"
echo "all passed"
