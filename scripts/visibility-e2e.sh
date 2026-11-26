#!/usr/bin/env bash
# Private, internal and public repositories with stock git: who can clone, who can push.
# Accounts as the devserver has them: ada (admin), bob (member), gus (a guest: signed in,
# but not a member, which is what "internal" admits).
#
#   scripts/visibility-e2e.sh [http://127.0.0.1:7878] [repo]      (a repository with no pushes yet)
set -euo pipefail
BASE="${1:-http://127.0.0.1:7878}"; REPO="${2:-pub}"
HOST="${BASE#http://}"; URL="mero://$HOST/$REPO"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
W="$(mktemp -d)"; trap 'rm -rf "$W"' EXIT
mkdir -p "$W/bin" "$W/config"
ln -s "$HERE/helper/git_remote_mero.py" "$W/bin/git-remote-mero"; ln -s "$HERE/helper/git_mero.py" "$W/bin/git-mero"
export PATH="$W/bin:$PATH" MERO_NO_CREDENTIAL_HELPER=1 GIT_TERMINAL_PROMPT=0 XDG_CONFIG_HOME="$W/config"
export GIT_AUTHOR_NAME=bob GIT_AUTHOR_EMAIL=bob@example.com GIT_COMMITTER_NAME=bob GIT_COMMITTER_EMAIL=bob@example.com
pass() { printf '  \033[32mok\033[0m  %s\n' "$*"; }
fail() { printf '  \033[31mFAIL\033[0m %s\n' "$*"; exit 1; }
as() { local who="$1"; shift; MERO_TOKEN="$who" "$@"; }
anon() { env -u MERO_TOKEN "$@"; }

echo "repo $URL"
git init -q -b main "$W/bob" && cd "$W/bob" && git remote add origin "$URL"
printf '# Open project\n' > README.md && git add -A && git commit -qm "First"
as bob git push -q origin main 2>/dev/null && pass "bob pushes" || fail "push"
[ "$(as bob git mero settings | python3 -c 'import json,sys; print(json.load(sys.stdin)["visibility"])')" = private ] && pass "a new repository is private" || fail "default"

# Private: a guest is out.
if as gus git clone -q "$URL" "$W/gus0" 2>/dev/null; then fail "a guest cloned a private repository"; fi
pass "private: a signed-in non-member cannot clone"
if as bob git mero visibility public >/dev/null 2>&1; then fail "a member changed visibility"; fi
pass "only an admin changes visibility"

# Public, with a public link.
as ada git mero visibility public >/dev/null && pass "ada makes it public" || fail "set public"
TOKEN=$(as ada git mero public-link | sed -n 's/^token: \([0-9a-f]*\).*/\1/p')
[ -n "$TOKEN" ] && pass "ada makes a public link" || fail "no link"
anon git clone -q "$URL?link=$TOKEN" "$W/anon" 2>/dev/null && pass "anyone with the link clones, signed out" || fail "anonymous clone"
diff -r --exclude=.git "$W/bob" "$W/anon" >/dev/null && git -C "$W/anon" fsck --no-dangling --no-progress && pass "the anonymous clone matches; fsck clean" || fail "clone differs"
[ -f "$W/config/git-mero/visitor.key" ] && pass "the visitor signed with its own key (kept for next time)" || fail "no visitor key"
cd "$W/bob" && echo more >> README.md && git commit -qam "More" && as bob git push -q origin main 2>/dev/null
anon git -C "$W/anon" pull -q 2>/dev/null && [ "$(git -C "$W/anon" rev-parse HEAD)" = "$(git rev-parse HEAD)" ] && pass "the visitor pulls new pushes" || fail "visitor pull"
cd "$W/anon" && echo x > x && git add -A && git commit -qm x
if anon git push -q origin main 2>"$W/err"; then fail "a visitor pushed"; fi
grep -q "read-only" "$W/err" && pass "a visitor cannot push" || fail "push message: $(cat "$W/err")"
if anon git clone -q "$URL?link=0000$TOKEN" "$W/bad" 2>/dev/null; then fail "a wrong token cloned"; fi
pass "a wrong token is refused"
CODE=$(python3 - "$URL" "$TOKEN" "$HERE/helper" <<'PY'
import sys, json, urllib.request, urllib.error
sys.path.insert(0, sys.argv[3])
from git_remote_mero import Remote, visitor_credential
r = Remote(sys.argv[1] + "?link=" + sys.argv[2])
blob = r.view("packsSince", {"epoch": 0, "from": 0})["packs"][0]["pack"]
req = urllib.request.Request(f"{r.base}/apps/{r.app}/blobs/{blob}", headers={"Authorization": "Bearer " + visitor_credential(sys.argv[2])})
try:
    urllib.request.urlopen(req); print("200")
except urllib.error.HTTPError as e:
    print(e.code, json.loads(e.read()).get("error"))
PY
)
[ "$CODE" = "403 VISITOR_ONLY" ] && pass "a visitor may not use the blob routes; only grants" || fail "blob route answered $CODE"

# Internal: signed-in accounts, no visitors.
as ada git -C "$W/bob" mero visibility internal >/dev/null && pass "ada makes it internal" || fail "set internal"
if anon git clone -q "$URL?link=$TOKEN" "$W/anon2" 2>/dev/null; then fail "a visitor cloned an internal repository"; fi
pass "internal: the public link no longer reads"
as gus git clone -q "$URL" "$W/gus" 2>/dev/null && pass "internal: a signed-in non-member clones" || fail "guest clone"
cd "$W/gus" && echo g > g && git add -A && git commit -qm g
if as gus git push -q origin main 2>/dev/null; then fail "a non-member pushed"; fi
pass "internal: reading is not writing"

as ada git -C "$W/bob" mero visibility private >/dev/null
if as gus git -C "$W/gus" fetch -q 2>/dev/null; then fail "a guest fetched a private repository"; fi
pass "back to private: the guest is out again"
echo "all passed"
