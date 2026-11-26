#!/usr/bin/env bash
# End to end for verified pushes (design doc, section 11): every push is checked by a
# verifier before any ref moves. Against a devserver started with --verify (it plays the
# verifier with the same code a compute run executes), or any repo in mode `external`.
#
#   (cd devserver && cargo run -- --verify --repo v1 --repo v2) &
#   scripts/verified-e2e.sh [http://127.0.0.1:7878] [repo] [second-repo]
set -euo pipefail
BASE="${1:-http://127.0.0.1:7878}"; REPO="${2:-v1}"; LATE="${3:-v2}"
URL="mero://${BASE#http://}/$REPO"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
BIN="$WORK/bin"; mkdir -p "$BIN"
ln -s "$HERE/helper/git_remote_mero.py" "$BIN/git-remote-mero"
ln -s "$HERE/helper/git_mero.py" "$BIN/git-mero"
export PATH="$BIN:$PATH" MERO_NO_CREDENTIAL_HELPER=1 GIT_TERMINAL_PROMPT=0
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.com GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.com
pass() { printf '  \033[32mok\033[0m  %s\n' "$*"; }
fail() { printf '  \033[31mFAIL\033[0m %s\n' "$*"; exit 1; }
as() { local who="$1"; shift; MERO_TOKEN="$who" "$@"; }
setting() { as bob git -C "$1" mero settings | python3 -c "import json,sys; print(json.load(sys.stdin)['$2'])"; }

echo "repo $URL"
cd "$WORK" && git init -q -b main bob && cd bob
git remote add origin "$URL"
[ "$(setting . verification)" = external ] && pass "the repository verifies pushes" || fail "start the devserver with --verify"
printf 'hello\n' > a.txt && git add -A && git commit -qm "First"
as bob git push -q origin main 2>/dev/null && pass "bob's first push is verified and accepted" || fail "first push"
[ "$(setting . verifiedBaseline)" = True ] && pass "the verifier left an object index" || fail "no index"
as cy git clone -q "$URL" "$WORK/cy" 2>/dev/null && diff -r --exclude=.git . "$WORK/cy" >/dev/null && pass "cy clones the verified history" || fail "clone"
for i in 1 2 3; do echo "$i" >> a.txt; git commit -qam "Change $i"; done
as bob git push -q origin main 2>/dev/null && pass "an incremental push verifies against the index" || fail "incremental"
as bob git mero activity | head -1 | grep -q "bob" && pass "activity lists it" || fail "activity"

cd "$WORK/cy" && echo x > x.txt && git add -A && git commit -qm "From cy"
if as cy git push -q origin main 2>"$WORK/err"; then fail "a stale push was accepted"; fi
grep -q "fetch first\|non-fast-forward\|rejected" "$WORK/err" && pass "cy's stale push is refused before verification" || fail "stale"
as cy git pull -q --rebase origin main 2>/dev/null && as cy git push -q origin main 2>/dev/null && pass "cy rebases and pushes" || fail "rebase"

# A forged push: commit A is never uploaded, B (its child) is, and main is claimed to point at
# B. A trusting server would accept it and break every clone; the verifier refuses it.
cd "$WORK/bob" && as bob git pull -q origin main 2>/dev/null
echo a > forged-a && git add -A && git commit -qm "Never uploaded"; A=$(git rev-parse HEAD)
echo b > forged-b && git add -A && git commit -qm "Uploaded"; B=$(git rev-parse HEAD)
OLD=$(git rev-parse origin/main)
if MERO_TOKEN=bob python3 - "$URL" "$A" "$B" "$OLD" "$HERE/helper" > "$WORK/forged" 2>&1 <<'PY'
import sys, tempfile, json
from pathlib import Path
url, a, b, old, helper = sys.argv[1:6]
sys.path.insert(0, helper)
from git_remote_mero import Remote, build_packs, wait_for_verdict
r = Remote(url)
with tempfile.TemporaryDirectory() as t:
    [pack] = build_packs([b], [a], Path(t), "15m")
    data = pack.read_bytes()
    ins = [{"pack": r.upload(data, "x"), "idx": r.upload(pack.with_suffix(".idx").read_bytes(), "y"), "file": r.upload_file(data)}]
op = r.call("proposePush", {"packs": ins, "updates": [{"name": "refs/heads/main", "old": old, "new": b, "force": False}]})
op = wait_for_verdict(r, op, False)
print(json.dumps(op))
sys.exit(0 if op["state"] == "refused" else 1)
PY
then grep -q "neither in the push nor in the repository" "$WORK/forged" && pass "a forged push missing its parent is refused by the verifier" || fail "forged: $(cat "$WORK/forged")"
else fail "forged push: $(cat "$WORK/forged")"; fi
git reset -q --hard "$OLD"
[ "$(as bob git ls-remote origin refs/heads/main 2>/dev/null | cut -f1)" = "$OLD" ] && pass "main did not move" || fail "main moved"

if as bob git push -q origin main 2>/dev/null; then pass "nothing to push is fine"; fi
git checkout -q -b feature && echo f > f && git add -A && git commit -qm feat
as bob git push -q origin feature 2>/dev/null && pass "a new branch is verified" || fail "branch"
as bob git push -q origin --delete feature 2>/dev/null && pass "deleting a branch needs no verification" || fail "delete"
git checkout -q main && git tag -a v1 -m v1 && as bob git push -q origin v1 2>/dev/null && pass "an annotated tag on a verified commit" || fail "tag"
for i in 4 5; do echo "$i" >> a.txt; git commit -qam "More $i"; as bob git push -q origin main 2>/dev/null; done
as bob git mero compact 2>/dev/null | grep -q "verified compaction" && pass "a verified compaction: $(setting . packs) pack(s) left" || fail "compaction"
as cy git clone -q "$URL" "$WORK/fresh" 2>/dev/null && git -C "$WORK/fresh" fsck --no-dangling --no-progress && pass "a fresh clone after it is complete (fsck)" || fail "fresh clone"

# Turning verification on later: unverified packs need a verified baseline first.
LURL="mero://${BASE#http://}/$LATE"
cd "$WORK" && git init -q -b main late && cd late && git remote add origin "$LURL"
as ada git mero verification off >/dev/null
echo 1 > one && git add -A && git commit -qm one && as bob git push -q origin main 2>/dev/null
as ada git mero verification external >/dev/null && pass "verification turned on for a repository with history" || fail "turn on"
echo 2 > two && git add -A && git commit -qm two
if as bob git push -q origin main 2>"$WORK/err"; then fail "a push without a baseline was accepted"; fi
grep -q "git mero compact" "$WORK/err" && pass "a push is refused until a baseline is verified" || fail "baseline message: $(cat "$WORK/err")"
as bob git mero compact 2>/dev/null | grep -q "verified baseline" && pass "git mero compact verifies the baseline" || fail "baseline"
as bob git push -q origin main 2>/dev/null && pass "then pushes verify again" || fail "push after baseline"
echo "all passed"
