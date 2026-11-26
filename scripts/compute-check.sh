#!/usr/bin/env bash
# Runs the app's verifyPacks compute method alone, on the job node's engine, with real git
# packs: `meroctl local compute run` (needs meroctl on PATH, or MEROCTL=path).
#   scripts/compute-check.sh
set -euo pipefail
M="${MEROCTL:-meroctl}"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
W="$(mktemp -d)"; trap 'rm -rf "$W"' EXIT
pass() { printf '  \033[32mok\033[0m  %s\n' "$*"; }
fail() { printf '  \033[31mFAIL\033[0m %s\n' "$*"; exit 1; }
"$M" app build "$HERE/app" --out "$W/git_repo.wasm" >/dev/null
C="$W/compute.component.wasm"
git init -q -b main "$W/r"
for i in 1 2 3; do seq 1 2000 | sed "s/^/line $i /" > "$W/r/f$i.txt"; git -C "$W/r" add -A; git -C "$W/r" -c user.name=a -c user.email=a@b commit -qm "c$i"; done
TIP=$(git -C "$W/r" rev-parse HEAD); FIRST=$(git -C "$W/r" rev-parse HEAD~2)
echo main | git -C "$W/r" pack-objects --revs --stdout -q > "$W/full.pack"
printf 'main\n^%s\n' "$FIRST" | git -C "$W/r" pack-objects --revs --stdout -q > "$W/inc.pack"
args() { echo "{\"op\":1,\"tips\":[\"$TIP\"],\"maxObjectBytes\":\"$2\",\"withIndex\":$1,\"sha256\":false}"; }
run() { "$M" local compute run "$C" --method verifyPacks "$@" 2>&1; }
run --args "$(args false 1000000)" --input "$W/full.pack" --out "$W/o1" --twice > "$W/log1"
grep -q '"ok": true' "$W/log1" && grep -q "both runs are identical" "$W/log1" && pass "a full pack verifies, deterministically" || fail "$(cat "$W/log1")"
run --args "$(args true 1000000)" --input "$W/inc.pack" --input "$W/o1/output-0" --out "$W/o2" > "$W/log2"
grep -q '"ok": true' "$W/log2" && pass "an incremental pack verifies against the index" || fail "$(cat "$W/log2")"
run --args "$(args false 1000000)" --input "$W/inc.pack" --out "$W/o3" > "$W/log3"
grep -q "neither in the push nor in the repository" "$W/log3" && pass "without the index its parent is missing: refused" || fail "$(cat "$W/log3")"
run --args "$(args false 100)" --input "$W/full.pack" --out "$W/o4" > "$W/log4"
grep -q "the limit is 100" "$W/log4" && pass "an object over the size limit: refused" || fail "$(cat "$W/log4")"
echo "all passed"
