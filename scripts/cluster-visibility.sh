#!/usr/bin/env bash
# Private, internal and public repositories on a REAL cluster (after scripts/cluster-up.sh):
# dan, an account outside the organization, and a signed-out visitor through a public link.
#
#   scripts/cluster-visibility.sh INSTANCE_ID [STATE_DIR]     (a fresh instance; STATE_DIR as cluster-up.sh)
#
# ada (owner) :7971, bob (member) :7972; dan gets his own account and proxy on :7974. Internal needs
# the instance to admit accounts outside the organization: `instance access APP --grant org --grant
# anyone`; public needs a public link, made with ada's passkey (`POST /apps/APP/public-links`).
set -euo pipefail
APP="${1:?usage: cluster-visibility.sh INSTANCE_ID [STATE_DIR]}"; S="${2:-$HOME/.git-on-calimero-cluster}"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
W="$(mktemp -d)"; trap 'rm -rf "$W"' EXIT
mkdir -p "$W/bin" "$W/config"
ln -s "$HERE/helper/git_remote_mero.py" "$W/bin/git-remote-mero"; ln -s "$HERE/helper/git_mero.py" "$W/bin/git-mero"
unset MERO_TOKEN
export PATH="$W/bin:$PATH" MERO_NO_CREDENTIAL_HELPER=1 GIT_TERMINAL_PROMPT=0 XDG_CONFIG_HOME="$W/config"
export GIT_AUTHOR_NAME=bob GIT_AUTHOR_EMAIL=bob@example.com GIT_COMMITTER_NAME=bob GIT_COMMITTER_EMAIL=bob@example.com
pass() { printf '  \033[32mok\033[0m  %s\n' "$*"; }
fail() { printf '  \033[31mFAIL\033[0m %s\n' "$*"; exit 1; }
url() { echo "mero://127.0.0.1:$1/$APP"; }
ADA="meroctl --home $S/ada"

# dan: signed up, in no organization of ada's, with his own proxy.
H="$S/dan"; mkdir -p "$H"
meroctl --home "$H" node list 2>/dev/null | grep -q '"local"' || meroctl --home "$H" node add local http://127.0.0.1:2501/ --allow-mock >/dev/null
meroctl --home "$H" whoami >/dev/null 2>&1 || meroctl --home "$H" login --dev-passkey "$H/dev-passkey.json" --name dan >/dev/null
curl -sf -m 2 http://127.0.0.1:7974/auth/me >/dev/null 2>&1 || { nohup meroctl --home "$H" proxy --listen 127.0.0.1:7974 > "$S/proxy-dan.log" 2>&1 & sleep 3; }

git init -q -b main "$W/bob" && cd "$W/bob" && git remote add origin "$(url 7972)"
printf '# Open project\n' > README.md && git add -A && git commit -qm First
git push -q origin main 2>/dev/null && pass "bob pushes" || fail "push"
if git clone -q "$(url 7974)" "$W/dan0" 2>/dev/null; then fail "dan cloned a private repository"; fi
pass "private: dan (outside the organization) cannot clone"

$ADA instance access "$APP" --grant org --grant anyone >/dev/null && pass "ada opens the instance to any signed-in account" || fail "access"
git remote set-url origin "$(url 7971)" && git mero visibility internal >/dev/null && git remote set-url origin "$(url 7972)" && pass "ada makes the repository internal" || fail "internal"
git clone -q "$(url 7974)" "$W/dan" 2>/dev/null && git -C "$W/dan" fsck --no-dangling --no-progress && pass "internal: dan clones; fsck clean" || fail "dan clone"
cd "$W/dan" && echo d > d && git add -A && git commit -qm d
if git push -q origin main 2>/dev/null; then fail "dan pushed"; fi
pass "internal: dan cannot push"

cd "$W/bob" && git remote set-url origin "$(url 7971)" && git mero visibility public >/dev/null && git remote set-url origin "$(url 7972)" && pass "ada makes it public" || fail "public"
TOKEN=$($ADA raw post "/apps/$APP/public-links" '{"label":"git"}' --dev-passkey "$S/ada/dev-passkey.json" | python3 -c 'import json,sys; print(json.load(sys.stdin)["token"])')
[ -n "$TOKEN" ] && pass "ada makes a public link (with her passkey)" || fail "link"
# The visitor's requests carry their own credential, which the proxy passes through as given.
git clone -q "$(url 7974)?link=$TOKEN" "$W/anon" 2>"$W/err" && diff -r --exclude=.git "$W/bob" "$W/anon" >/dev/null && git -C "$W/anon" fsck --no-dangling --no-progress \
  && pass "a signed-out visitor clones with the link; fsck clean" || fail "visitor clone: $(cat "$W/err")"
echo more >> README.md && git commit -qam More && git push -q origin main 2>/dev/null
git -C "$W/anon" pull -q 2>/dev/null && [ "$(git -C "$W/anon" rev-parse HEAD)" = "$(git rev-parse HEAD)" ] && pass "the visitor pulls a new push (grants)" || fail "visitor pull"
cd "$W/anon" && echo x > x && git add -A && git commit -qm x
if git push -q origin main 2>/dev/null; then fail "a visitor pushed"; fi
pass "a visitor cannot push"

cd "$W/bob" && git remote set-url origin "$(url 7971)" && git mero visibility private >/dev/null && git remote set-url origin "$(url 7972)"
if git -C "$W/anon" fetch -q 2>/dev/null; then fail "the visitor fetched a private repository"; fi
if git -C "$W/dan" fetch -q 2>/dev/null; then fail "dan fetched a private repository"; fi
pass "back to private: the visitor and dan are out"
echo "all passed"
