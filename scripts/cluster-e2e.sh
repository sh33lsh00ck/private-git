#!/usr/bin/env bash
# End to end against a REAL Calimero cluster, through one `meroctl proxy` per account:
# clone, push, a lost race, protection, tags, branch delete, compaction and a clone after it,
# with stock git and the mero:// helper. Mirrors scripts/e2e.sh (the devserver version);
# instead of MERO_TOKEN=<account>, each account reaches the cluster through its own proxy,
# which holds that account's session (see CLUSTER-NOTES.md, scripts/cluster-up.sh).
#
#   scripts/cluster-e2e.sh INSTANCE_ID [ADA_PORT BOB_PORT CY_PORT]     (defaults 7971 7972 7973)
#
# ada must be an admin of the instance's organization; bob and cy members. The instance must
# hold an empty repository (a fresh `git-repo` instance).
set -euo pipefail
INSTANCE="${1:?usage: cluster-e2e.sh INSTANCE_ID [ADA_PORT BOB_PORT CY_PORT]}"
declare -A PORT=([ada]="${2:-7971}" [bob]="${3:-7972}" [cy]="${4:-7973}")
# Every clone's origin is this canonical URL; `as WHO` rewrites it to WHO's proxy with git's
# url.<base>.insteadOf (given in the environment, so it reaches the helper's own git calls and
# `git remote get-url`, which git-mero reads).
CANON="mero://cluster"
URL="$CANON/$INSTANCE"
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
as() {
  local who="$1"; shift
  GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0="url.mero://127.0.0.1:${PORT[$who]}/.insteadOf" \
    GIT_CONFIG_VALUE_0="$CANON/" "$@"
}

declare -A ID
for who in ada bob cy; do
  me=$(curl -sf "http://127.0.0.1:${PORT[$who]}/auth/me") || fail "no meroctl proxy for $who on port ${PORT[$who]}"
  ID[$who]=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["accountId"])' "$me")
  curl -sf -X POST "http://127.0.0.1:${PORT[$who]}/apps/$INSTANCE/views" -H 'content-type: application/json' \
    -d '{"method":"refs","args":{}}' >/dev/null || fail "$who cannot read instance $INSTANCE"
done
refs=$(curl -sf -X POST "http://127.0.0.1:${PORT[bob]}/apps/$INSTANCE/views" -H 'content-type: application/json' -d '{"method":"refs","args":{}}')
python3 -c 'import json,sys; sys.exit(1 if json.loads(sys.argv[1])["result"]["refs"] else 0)' "$refs" \
  || fail "instance $INSTANCE already holds refs: use a fresh instance"

echo "repo $URL  (ada :${PORT[ada]}, bob :${PORT[bob]}, cy :${PORT[cy]})"
: > "$WORK/err"
cd "$WORK"
git init -q -b main bob && cd bob
printf '# Website\n\nHello from Calimero.\n' > README.md
mkdir -p src && printf 'export const x = 1;\n' > src/index.ts
git add -A && git commit -qm "Initial commit"
git remote add origin "$URL"
as bob git push -q origin main 2>"$WORK/err" && pass "bob pushes main" || fail "bob pushes main"
cd "$WORK"

as cy git clone -q "$URL" cy 2>"$WORK/err" && pass "cy clones" || fail "cy clones"
diff -r --exclude=.git bob cy >/dev/null && pass "the clone matches" || fail "clone differs"

cd "$WORK/cy" && echo "body { margin: 0 }" > style.css && git add -A && git commit -qm "Add stylesheet"
as cy git push -q origin main 2>"$WORK/err" && pass "cy pushes" || fail "cy pushes"

cd "$WORK/bob" && echo "export const y = 2;" >> src/index.ts && git commit -qam "Add y"
if as bob git push -q origin main 2>"$WORK/err"; then fail "a stale push was accepted"; fi
grep -q "fetch first\|non-fast-forward\|rejected" "$WORK/err" && pass "bob's stale push is refused (compare-and-swap)" || fail "bob's stale push is refused (compare-and-swap)"
as bob git pull -q --rebase origin main 2>"$WORK/err" && as bob git push -q origin main 2>"$WORK/err" && pass "bob rebases and pushes" || fail "bob rebases and pushes"

# The compare-and-swap itself, on the server: a push call whose `old` is stale changes nothing.
# (Above, git refused bob's stale push on its own, from the advertised refs; this goes past git.)
first=$(git -C "$WORK/bob" rev-list --max-parents=0 main); tip=$(git -C "$WORK/bob" rev-parse main)
out=$(curl -s -X POST "http://127.0.0.1:${PORT[bob]}/apps/$INSTANCE/intents" -H 'content-type: application/json' \
  -d "{\"method\":\"push\",\"args\":{\"packs\":[],\"commits\":[],\"updates\":[{\"name\":\"refs/heads/main\",\"old\":\"$first\",\"new\":\"$tip\",\"force\":true}]}}")
python3 -c 'import json,sys; r=json.loads(sys.argv[1])["result"]; sys.exit(0 if not r["ok"] and r["refs"][0]["status"]=="fetch first" else 1)' "$out" \
  && pass "the app refuses a push call with a stale old (fetch first), even forced" || { echo "$out" > "$WORK/err"; fail "server-side compare-and-swap"; }

# Two pushes racing for the same ref from two accounts at once: exactly one may win.
cd "$WORK" && as cy git -C cy pull -q origin main 2>"$WORK/err"
(cd "$WORK/bob" && echo race-b > race.txt && git add -A && git commit -qm "Race from bob")
(cd "$WORK/cy" && echo race-c > race.txt && git add -A && git commit -qm "Race from cy")
race() { if as "$1" git -C "$WORK/$1" push -q origin main 2>"$WORK/race-$1"; then echo 0; else echo 1; fi > "$WORK/race-$1.rc"; }
race bob & race cy &
wait
wins=0; for who in bob cy; do [ "$(cat "$WORK/race-$who.rc")" = 0 ] && wins=$((wins + 1)); done
if [ "$wins" = 1 ]; then pass "two concurrent pushes: one wins, the other is refused"
else cat "$WORK/race-bob" "$WORK/race-cy" > "$WORK/err"; fail "two concurrent pushes: $wins won"; fi
loser=bob; [ "$(cat "$WORK/race-bob.rc")" = 0 ] && loser=cy
where="by git, from the advertised refs"; grep -q "remote rejected" "$WORK/race-$loser" && where="by the app (compare-and-swap)"
grep -q "fetch first\|non-fast-forward\|rejected" "$WORK/race-$loser" && pass "the loser ($loser) is told to fetch first, $where" || { cp "$WORK/race-$loser" "$WORK/err"; fail "the race's loser is refused with fetch first"; }
as $loser git -C "$WORK/$loser" pull -q --rebase -X theirs origin main 2>"$WORK/err" \
  && as $loser git -C "$WORK/$loser" push -q origin main 2>"$WORK/err" && pass "$loser rebases and pushes after losing the race" || fail "$loser rebases after the race"
as bob git -C "$WORK/bob" pull -q --rebase origin main 2>"$WORK/err" || fail "bob catches up"

cd "$WORK"
as ada git -C cy pull -q --rebase origin main 2>"$WORK/err"
as ada git -C cy mero protect main >/dev/null 2>"$WORK/err" && pass "ada protects main" || fail "ada protects main"
if as bob git -C cy mero unprotect main >/dev/null 2>"$WORK/err"; then fail "a member unprotected main"; fi
grep -qi "forbidden\|admin\|403\|APP_ERROR" "$WORK/err" && pass "bob (a member) may not unprotect main" || fail "bob (a member) may not unprotect main"
cd "$WORK/bob" && git commit -q --amend -m "Rewritten" && \
  if as bob git push -q -f origin main 2>"$WORK/err"; then fail "a force-push to a protected branch was accepted"; fi
grep -q "protected" "$WORK/err" && pass "a force-push to protected main is refused" || fail "a force-push to protected main is refused"
git reset -q --hard origin/main

git tag -a v1.0 -m "First release" && as bob git push -q origin v1.0 2>"$WORK/err" && pass "bob pushes an annotated tag" || fail "bob pushes an annotated tag"
git checkout -q -b feature && echo "new" > feature.txt && git add -A && git commit -qm "Feature work"
as bob git push -q origin feature 2>"$WORK/err" && pass "bob pushes a branch" || fail "bob pushes a branch"
as bob git push -q origin --delete feature 2>"$WORK/err" && pass "bob deletes the branch" || fail "bob deletes the branch"

for i in 1 2 3; do echo "$i" > "n$i.txt"; git add -A; git commit -qm "Note $i"; git checkout -q main; git merge -q --ff-only feature 2>/dev/null || true; git checkout -q feature; done
git checkout -q main && git merge -q --ff-only feature && as bob git push -q origin main 2>"$WORK/err" && pass "bob pushes more history" || fail "bob pushes more history"

settings() { as bob git mero settings 2>"$WORK/err" | python3 -c 'import json,sys; print(json.load(sys.stdin)["packs"])'; }
before=$(settings)
as bob git mero compact >/dev/null 2>"$WORK/err" && after=$(settings) || after="?"
[ "$after" = 1 ] && pass "compaction: $before packs -> $after" || fail "compaction: $before packs -> $after"

cd "$WORK"
as cy git -C cy pull -q --rebase origin main 2>"$WORK/err" && pass "cy fetches across the compaction" || fail "cy fetches across the compaction"
as cy git clone -q "$URL" fresh 2>"$WORK/err" && [ "$(git -C fresh rev-parse HEAD)" = "$(git -C bob rev-parse main)" ] && pass "a fresh clone after compaction has main" || fail "a fresh clone after compaction has main"
git -C fresh fsck --no-dangling --no-progress 2>"$WORK/err" && pass "fsck of the fresh clone is clean" || fail "fsck of the fresh clone is clean"
[ "$(git -C fresh tag)" = "v1.0" ] && pass "the tag came along" || fail "the tag came along"
log=$(as ada git -C fresh mero activity 2>"$WORK/err") && echo "$log" | grep -q "${ID[bob]}" && echo "$log" | grep -q "${ID[cy]}" \
  && pass "activity names both pushers" || fail "activity names both pushers"
echo "all passed"
