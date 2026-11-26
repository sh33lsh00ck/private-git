#!/usr/bin/env bash
# Verified pushes on a REAL cluster with a job node: the app's verifyPacks compute method
# runs on the job node and the refs move only after its verdict (design doc, section 11).
#
#   scripts/cluster-verified.sh mero://127.0.0.1:PROXY_PORT/APP_ID
#
# The instance must come from a .mpk that carries the compute component
# (meroctl app build app --out A --compute-out C; meroctl app pack --wasm A --compute C ...),
# hold an empty repository, and the proxy's account must be an admin of its organization.
# docs/cluster.md has the commands for a cluster with a job node.
set -euo pipefail
URL="${1:?usage: cluster-verified.sh mero://127.0.0.1:PORT/APP_ID}"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
W="$(mktemp -d)"; trap 'rm -rf "$W"' EXIT
mkdir -p "$W/bin"; ln -s "$HERE/helper/git_remote_mero.py" "$W/bin/git-remote-mero"; ln -s "$HERE/helper/git_mero.py" "$W/bin/git-mero"
unset MERO_TOKEN
export PATH="$W/bin:$PATH" MERO_NO_CREDENTIAL_HELPER=1 GIT_TERMINAL_PROMPT=0
export GIT_AUTHOR_NAME=owner GIT_AUTHOR_EMAIL=owner@example.com GIT_COMMITTER_NAME=owner GIT_COMMITTER_EMAIL=owner@example.com
pass() { printf '  \033[32mok\033[0m  %s\n' "$*"; }
fail() { printf '  \033[31mFAIL\033[0m %s\n' "$*"; exit 1; }
t0() { date +%s.%N; }
secs() { python3 -c "print(f'{$(date +%s.%N) - $1:.1f}')"; }

git init -q -b main "$W/a" && cd "$W/a" && git remote add origin "$URL"
git mero verification compute >/dev/null && pass "verification: a compute run on a job node" || fail "set mode"
printf '# Verified\n' > README.md && seq 1 3000 > numbers.txt && git add -A && git commit -qm "First"
s=$(t0); git push -q origin main 2>"$W/err" && pass "the first push is verified on the job node ($(secs $s) s)" || fail "push: $(cat "$W/err")"
OP=$(git mero activity >/dev/null; python3 - "$URL" "$HERE/helper" <<'PY'
import sys; sys.path.insert(0, sys.argv[2])
from git_remote_mero import Remote
r = Remote(sys.argv[1]); print(r.view("opStatus", {"id": 1})["run"])
PY
)
[ -n "$OP" ] && [ "$OP" != None ] && pass "it ran as compute run $OP" || fail "no run id"
git clone -q "$URL" "$W/b" 2>/dev/null && diff -r --exclude=.git . "$W/b" >/dev/null && pass "the verified history clones" || fail "clone"
for i in 1 2; do echo "$i" >> numbers.txt; git commit -qam "Change $i"; done
s=$(t0); git push -q origin main 2>/dev/null && pass "an incremental push verifies against the index ($(secs $s) s)" || fail "incremental"

echo a > forged-a && git add -A && git commit -qm "Never uploaded"; A=$(git rev-parse HEAD)
echo b > forged-b && git add -A && git commit -qm "Uploaded"; B=$(git rev-parse HEAD)
OLD=$(git rev-parse origin/main)
python3 - "$URL" "$A" "$B" "$OLD" "$HERE/helper" > "$W/forged" 2>&1 <<'PY' || true
import sys, tempfile, json
from pathlib import Path
url, a, b, old, helper = sys.argv[1:6]
sys.path.insert(0, helper)
from git_remote_mero import Remote, build_packs, wait_for_verdict
r = Remote(url)
with tempfile.TemporaryDirectory() as t:
    [pack] = build_packs([b], [a], Path(t), "15m")
    data = pack.read_bytes()
    ins = [{"pack": r.upload(data, "application/x-git-packed-objects"), "idx": r.upload(pack.with_suffix(".idx").read_bytes(), "application/x-git-packed-objects-toc"), "file": r.upload_file(data)}]
op = r.call("proposePush", {"packs": ins, "updates": [{"name": "refs/heads/main", "old": old, "new": b, "force": False}]})
print(json.dumps(wait_for_verdict(r, op, False)))
PY
grep -q '"state": "refused"' "$W/forged" && grep -q "neither in the push nor in the repository" "$W/forged" \
  && pass "a forged push missing its parent is refused by the job node" || fail "forged: $(cat "$W/forged")"
git reset -q --hard "$OLD"
[ "$(git ls-remote origin refs/heads/main 2>/dev/null | cut -f1)" = "$OLD" ] && pass "main did not move" || fail "main moved"
git checkout -q -b feature && echo f > f && git add -A && git commit -qm feat && git push -q origin feature 2>/dev/null && pass "a branch is verified" || fail "branch"
git checkout -q main && git push -q origin --delete feature 2>/dev/null && pass "a delete needs no run" || fail "delete"
s=$(t0); git mero compact 2>/dev/null | grep -q "verified compaction" && pass "a verified compaction ($(secs $s) s)" || fail "compaction"
git clone -q "$URL" "$W/c" 2>/dev/null && git -C "$W/c" fsck --no-dangling --no-progress && pass "a fresh clone after it is complete (fsck)" || fail "fresh clone"
echo "all passed"
