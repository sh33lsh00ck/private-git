#!/usr/bin/env bash
# End to end against a running devserver: clone, push, a lost race, protection, tags,
# compaction and a clone after it, with stock git and the mero:// helper.
#
#   (cd devserver && cargo run -- --repo website) &   # then:
#   scripts/e2e.sh [http://127.0.0.1:7878] [repo]
set -euo pipefail
BASE="${1:-http://127.0.0.1:7878}"
REPO="${2:-e2e-$RANDOM}"
HOST="${BASE#http://}"
URL="mero://$HOST/$REPO"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

BIN="$WORK/bin"; mkdir -p "$BIN"
ln -s "$HERE/helper/git_remote_mero.py" "$BIN/git-remote-mero"
ln -s "$HERE/helper/git_mero.py" "$BIN/git-mero"
export PATH="$BIN:$PATH" MERO_NO_CREDENTIAL_HELPER=1 GIT_TERMINAL_PROMPT=0
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.com GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.com

pass() { printf '  \033[32mok\033[0m  %s\n' "$*"; }
fail() { printf '  \033[31mFAIL\033[0m %s\n' "$*"; exit 1; }
as() { local who="$1"; shift; MERO_TOKEN="$who" "$@"; }

curl -sf "$BASE/dev/repos" | grep -q "\"$REPO\"" || fail "devserver at $BASE has no repo $REPO (start it with --repo $REPO)"

echo "repo $URL"
cd "$WORK"
git init -q -b main bob && cd bob
printf '# Website\n\nHello from Calimero.\n' > README.md
mkdir -p src && printf 'export const x = 1;\n' > src/index.ts
git add -A && git commit -qm "Initial commit"
git remote add origin "$URL"
as bob git push -q origin main 2>/dev/null && pass "bob pushes main" || fail "bob pushes main"
cd "$WORK"

as cy git clone -q "$URL" cy 2>/dev/null && pass "cy clones" || fail "cy clones"
diff -r --exclude=.git bob cy >/dev/null && pass "the clone matches" || fail "clone differs"

cd "$WORK/cy" && echo "body { margin: 0 }" > style.css && git add -A && git commit -qm "Add stylesheet"
as cy git push -q origin main 2>/dev/null && pass "cy pushes" || fail "cy pushes"

cd "$WORK/bob" && echo "export const y = 2;" >> src/index.ts && git commit -qam "Add y"
if as bob git push -q origin main 2>"$WORK/err"; then fail "a stale push was accepted"; fi
grep -q "fetch first\|non-fast-forward\|rejected" "$WORK/err" && pass "bob's stale push is refused (compare-and-swap)" || fail "bob's stale push is refused (compare-and-swap)"
as bob git pull -q --rebase origin main 2>/dev/null && as bob git push -q origin main 2>/dev/null && pass "bob rebases and pushes" || fail "bob rebases and pushes"

cd "$WORK"
as ada git -C cy pull -q origin main 2>/dev/null
as ada git -C cy mero protect main >/dev/null && pass "ada protects main" || fail "ada protects main"
cd "$WORK/bob" && git commit -q --amend -m "Rewritten" && \
  if as bob git push -q -f origin main 2>"$WORK/err"; then fail "a force-push to a protected branch was accepted"; fi
grep -q "protected" "$WORK/err" && pass "a force-push to protected main is refused" || fail "a force-push to protected main is refused"
git reset -q --hard origin/main

git tag -a v1.0 -m "First release" && as bob git push -q origin v1.0 2>/dev/null && pass "bob pushes an annotated tag" || fail "bob pushes an annotated tag"
git checkout -q -b feature && echo "new" > feature.txt && git add -A && git commit -qm "Feature work"
as bob git push -q origin feature 2>/dev/null && pass "bob pushes a branch" || fail "bob pushes a branch"
as bob git push -q origin --delete feature 2>/dev/null && pass "bob deletes the branch" || fail "bob deletes the branch"

for i in 1 2 3; do echo "$i" > "n$i.txt"; git add -A; git commit -qm "Note $i"; git checkout -q main; git merge -q --ff-only feature 2>/dev/null || true; git checkout -q feature; done
git checkout -q main && git merge -q --ff-only feature && as bob git push -q origin main 2>/dev/null && pass "bob pushes more history" || fail "bob pushes more history"

before=$(as bob git mero settings | python3 -c 'import json,sys; print(json.load(sys.stdin)["packs"])')
as bob git mero compact >/dev/null && after=$(as bob git mero settings | python3 -c 'import json,sys; print(json.load(sys.stdin)["packs"])')
[ "$after" = 1 ] && pass "compaction: $before packs -> $after" || fail "compaction: $before packs -> $after"

cd "$WORK"
as cy git -C cy pull -q origin main 2>/dev/null && pass "cy fetches across the compaction" || fail "cy fetches across the compaction"
as cy git clone -q "$URL" fresh 2>/dev/null && [ "$(git -C fresh rev-parse HEAD)" = "$(git -C bob rev-parse main)" ] && pass "a fresh clone after compaction has main" || fail "a fresh clone after compaction has main"
git -C fresh fsck --no-dangling --no-progress && pass "fsck of the fresh clone is clean" || fail "fsck of the fresh clone is clean"
[ "$(git -C fresh tag)" = "v1.0" ] && pass "the tag came along" || fail "the tag came along"
echo "all passed"
