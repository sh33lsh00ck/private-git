#!/usr/bin/env bash
# End to end for the smart-HTTP bridge (`git mero serve`) against a running devserver: stock git
# with NO remote helper on PATH clones, pushes, loses a race, hits protection, pushes tags and
# deletes branches over http://127.0.0.1:PORT/REPO.git; a mero:// client cross-checks.
#
#   (cd devserver && cargo run -- --repo bridge) &   # then:
#   scripts/bridge-e2e.sh [http://127.0.0.1:7878] [repo]     # the repo must have no pushes yet
set -euo pipefail
BASE="${1:-http://127.0.0.1:7878}"
REPO="${2:-bridge-$RANDOM}"
HOST="${BASE#http://}"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
WORK="$(mktemp -d)"
BRIDGE_PID=
cleanup() { [ -n "$BRIDGE_PID" ] && kill "$BRIDGE_PID" 2>/dev/null; wait 2>/dev/null; rm -rf "$WORK"; }
trap cleanup EXIT

# The test's own git: no helper on PATH, no user or system config, never a prompt. The
# password is asked through GIT_ASKPASS (the bridge takes the account from the username).
export HOME="$WORK/home" GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0 MERO_NO_CREDENTIAL_HELPER=1
mkdir -p "$HOME"
printf '#!/bin/sh\necho x\n' > "$WORK/askpass" && chmod +x "$WORK/askpass"
export GIT_ASKPASS="$WORK/askpass"
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.com GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.com
unset MERO_TOKEN

pass() { printf '  \033[32mok\033[0m  %s\n' "$*"; }
fail() { printf '  \033[31mFAIL\033[0m %s\n' "$*"; [ -f "$WORK/bridge.log" ] && sed 's/^/    bridge: /' "$WORK/bridge.log" | tail -20; exit 1; }
# A mero:// client for the cross-check, with the helper on PATH for that command only.
MBIN="$WORK/mbin"; mkdir -p "$MBIN"
ln -s "$HERE/helper/git_remote_mero.py" "$MBIN/git-remote-mero"
mero() { local who="$1"; shift; PATH="$MBIN:$PATH" MERO_TOKEN="$who" "$@"; }

curl -sf "$BASE/dev/repos" | grep -q "\"$REPO\"" || fail "devserver at $BASE has no repo $REPO (start it with --repo $REPO)"
! command -v git-remote-mero >/dev/null || fail "git-remote-mero is on PATH; this test needs stock git without it"

PORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
python3 "$HERE/helper/git_mero.py" serve --listen "127.0.0.1:$PORT" --remote-base "mero://$HOST" \
  --cache "$WORK/cache" 2>"$WORK/bridge.log" &
BRIDGE_PID=$!
for _ in $(seq 50); do curl -s -o /dev/null "http://127.0.0.1:$PORT/" && break; sleep 0.1; done
B="127.0.0.1:$PORT/$REPO.git"
url() { echo "http://$1@$B"; }
echo "repo http://$B -> mero://$HOST/$REPO"

code=$(curl -s -o /dev/null -w '%{http_code}' "http://$B/info/refs?service=git-upload-pack")
[ "$code" = 401 ] && curl -s -D - -o /dev/null "http://$B/info/refs?service=git-upload-pack" | grep -qi '^WWW-Authenticate: Basic' \
  && pass "no credentials: 401 with WWW-Authenticate: Basic" || fail "no credentials: 401 (got $code)"
code=$(curl -s -o /dev/null -w '%{http_code}' -u bob:x -H 'Origin: http://example.com' "http://$B/info/refs?service=git-upload-pack")
[ "$code" = 403 ] && pass "a browser request (Origin) is refused" || fail "a browser request (Origin) is refused (got $code)"
code=$(curl -s -o /dev/null -w '%{http_code}' -u bob:x -H 'Host: example.com' "http://$B/info/refs?service=git-upload-pack")
[ "$code" = 403 ] && pass "a non-loopback Host is refused" || fail "a non-loopback Host is refused (got $code)"

cd "$WORK"
git clone -q "$(url bob)" bob 2>"$WORK/err" && pass "bob clones the empty repo" || fail "bob clones the empty repo: $(cat "$WORK/err")"
cd bob && git checkout -q -b main
printf '# Website\n\nHello from Calimero.\n' > README.md
mkdir -p src && printf 'export const x = 1;\n' > src/index.ts
git add -A && git commit -qm "Initial commit"
git push -q origin main 2>"$WORK/err" && pass "bob pushes main" || fail "bob pushes main: $(cat "$WORK/err")"
cd "$WORK"

git clone -q "$(url cy)" cy 2>/dev/null && pass "cy clones" || fail "cy clones"
diff -r --exclude=.git bob cy >/dev/null && [ "$(git -C cy rev-parse HEAD)" = "$(git -C bob rev-parse HEAD)" ] \
  && pass "the clone matches" || fail "clone differs"

cd "$WORK/cy" && echo "body { margin: 0 }" > style.css && git add -A && git commit -qm "Add stylesheet"
git push -q origin main 2>/dev/null && pass "cy pushes" || fail "cy pushes"

cd "$WORK/bob" && echo "export const y = 2;" >> src/index.ts && git commit -qam "Add y"
if git push -q origin main 2>"$WORK/err"; then fail "a stale push was accepted"; fi
grep -q "fetch first\|non-fast-forward" "$WORK/err" && pass "bob's stale push is refused (fetch first)" || fail "bob's stale push is refused: $(cat "$WORK/err")"
git pull -q --rebase origin main 2>/dev/null && git push -q origin main 2>/dev/null && pass "bob rebases and pushes" || fail "bob rebases and pushes"

curl -sf -X POST "$BASE/apps/$REPO/intents" -H 'Authorization: Bearer ada' -H 'Content-Type: application/json' \
  -d '{"method":"setProtected","args":{"name":"refs/heads/main","protected":true}}' >/dev/null \
  && pass "ada protects main" || fail "ada protects main"
git commit -q --amend -m "Rewritten"
if git push -q -f origin main 2>"$WORK/err"; then fail "a force-push to a protected branch was accepted"; fi
grep -q "remote:.*protected" "$WORK/err" && pass "a force-push to protected main is refused, and the reason reaches the client" \
  || fail "a force-push to protected main is refused: $(cat "$WORK/err")"
git fetch -q origin && git reset -q --hard origin/main
app_main=$(curl -sf -X POST "$BASE/apps/$REPO/views" -H 'Authorization: Bearer bob' -H 'Content-Type: application/json' \
  -d '{"method":"refs","args":{}}' | python3 -c 'import json,sys; print({r["name"]: r["oid"] for r in json.load(sys.stdin)["result"]["refs"]}["refs/heads/main"])')
[ "$(git rev-parse HEAD)" = "$app_main" ] && [ "$(git ls-remote origin refs/heads/main 2>/dev/null | cut -f1)" = "$app_main" ] \
  && pass "after the refusal the bridge serves main as the app has it" || fail "after the refusal the bridge serves main as the app has it"

git tag -a v1.0 -m "First release" && git push -q origin v1.0 2>/dev/null && pass "bob pushes an annotated tag" || fail "bob pushes an annotated tag"
git checkout -q -b feature && echo "new" > feature.txt && git add -A && git commit -qm "Feature work"
git push -q origin feature 2>/dev/null && pass "bob pushes a branch" || fail "bob pushes a branch"
git push -q origin --delete feature 2>/dev/null && [ -z "$(git ls-remote origin refs/heads/feature 2>/dev/null)" ] \
  && ! curl -sf -X POST "$BASE/apps/$REPO/views" -H 'Authorization: Bearer bob' -H 'Content-Type: application/json' \
       -d '{"method":"refs","args":{}}' | grep -q 'refs/heads/feature' \
  && pass "bob deletes the branch" || fail "bob deletes the branch"
git checkout -q main && git merge -q --ff-only feature && git push -q origin main 2>/dev/null && pass "bob pushes more history" || fail "bob pushes more history"

cd "$WORK"
mero cy git clone -q "mero://$HOST/$REPO" direct 2>/dev/null && [ "$(git -C direct rev-parse HEAD)" = "$(git -C bob rev-parse main)" ] \
  && [ "$(git -C direct tag)" = "v1.0" ] && pass "a mero:// client sees the bridge's pushes (main and the tag)" || fail "a mero:// client sees the bridge's pushes"
cd direct && echo "direct" > direct.txt && git add -A && git commit -qm "Pushed over mero://" && mero cy git push -q origin main 2>/dev/null
cd "$WORK/cy" && git pull -q origin main 2>/dev/null && [ "$(git rev-parse HEAD)" = "$(git -C "$WORK/direct" rev-parse HEAD)" ] \
  && pass "a bridge client pulls a push made over mero://" || fail "a bridge client pulls a push made over mero://"

cd "$WORK"
git clone -q "$(url cy)" p1 2>/dev/null & a=$!
git clone -q "$(url bob)" p2 2>/dev/null & b=$!
wait $a && wait $b && [ "$(git -C p1 rev-parse HEAD)" = "$(git -C p2 rev-parse HEAD)" ] && pass "two concurrent clones agree" || fail "two concurrent clones agree"
git clone -q "$(url cy)" fresh 2>/dev/null && [ "$(git -C fresh rev-parse HEAD)" = "$(git -C direct rev-parse HEAD)" ] \
  && pass "a fresh clone has main" || fail "a fresh clone has main"
git -C fresh fsck --no-dangling --no-progress && pass "fsck of the fresh clone is clean" || fail "fsck of the fresh clone is clean"
[ "$(git -C fresh tag)" = "v1.0" ] && pass "the tag came along" || fail "the tag came along"
! grep -q "x@\|Authorization\|Basic " "$WORK/bridge.log" && pass "the bridge log holds no credentials" || fail "the bridge log holds credentials"
echo "all passed"
