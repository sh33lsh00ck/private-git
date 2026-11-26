#!/usr/bin/env bash
# Fills a devserver repo with a small project: three authors, a few weeks of history, a merged
# feature branch, a tag, an open branch and a pull request. For trying the web UI.
#
#   scripts/seed-demo.sh [http://127.0.0.1:7878] [repo]
set -euo pipefail
BASE="${1:-http://127.0.0.1:7878}"; REPO="${2:-website}"
URL="mero://${BASE#http://}/$REPO"
HERE="$(cd "$(dirname "$0")/.." && pwd)"
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/bin"
ln -s "$HERE/helper/git_remote_mero.py" "$WORK/bin/git-remote-mero"
ln -s "$HERE/helper/git_mero.py" "$WORK/bin/git-mero"
export PATH="$WORK/bin:$PATH" MERO_NO_CREDENTIAL_HELPER=1 GIT_TERMINAL_PROMPT=0

day=86400; start=$(( $(date +%s) - 40 * day )); t=$start
commit() { # who message
  local who="$1"; shift
  t=$(( t + (RANDOM % 3 + 1) * day / 2 ))
  GIT_AUTHOR_NAME="$who" GIT_AUTHOR_EMAIL="$who@example.com" GIT_COMMITTER_NAME="$who" GIT_COMMITTER_EMAIL="$who@example.com" \
  GIT_AUTHOR_DATE="@$t +0000" GIT_COMMITTER_DATE="@$t +0000" git commit -qam "$*" 2>/dev/null || \
  GIT_AUTHOR_NAME="$who" GIT_AUTHOR_EMAIL="$who@example.com" GIT_COMMITTER_NAME="$who" GIT_COMMITTER_EMAIL="$who@example.com" \
  GIT_AUTHOR_DATE="@$t +0000" GIT_COMMITTER_DATE="@$t +0000" git commit -qm "$*"
}

cd "$WORK" && git init -q -b main site && cd site
cat > README.md <<'MD'
# Acme website

The marketing site for **Acme**, built with a tiny static generator.

## Getting started

```sh
npm install
npm run dev
```

## Layout

- `src/` the generator and page templates
- `public/` static assets copied as they are
- `tests/` checks for links and redirects

> Hosted on a confidential Calimero cluster: the code never leaves attested nodes in the clear.
MD
mkdir -p src public tests
printf '{\n  "name": "acme-website",\n  "version": "0.1.0",\n  "scripts": { "dev": "node src/build.js --watch", "test": "node tests/run.js" }\n}\n' > package.json
cat > src/build.js <<'JS'
// Builds every page in src/pages into dist/.
import { readdir, readFile, writeFile, mkdir } from "node:fs/promises";

const PAGES = "src/pages";
const OUT = "dist";

export async function build() {
  await mkdir(OUT, { recursive: true });
  for (const name of await readdir(PAGES)) {
    const body = await readFile(`${PAGES}/${name}`, "utf8");
    await writeFile(`${OUT}/${name}`, layout(body));
  }
}

function layout(body) {
  return `<!doctype html><title>Acme</title>${body}`;
}

build();
JS
printf 'node_modules/\ndist/\n' > .gitignore
git add -A; commit ada "Initial commit"
mkdir -p src/pages; printf '<h1>Welcome to Acme</h1>\n<p>We make things.</p>\n' > src/pages/index.html; git add -A; commit ada "Add the home page"
printf 'body { font-family: system-ui; margin: 0 auto; max-width: 42rem; }\n' > public/style.css; git add -A; commit bob "Add a stylesheet"
cat > tests/run.js <<'JS'
// Checks that every internal link points at a page that exists.
import { readdir, readFile } from "node:fs/promises";

const pages = new Set(await readdir("dist"));
let broken = 0;
for (const page of pages) {
  const html = await readFile(`dist/${page}`, "utf8");
  for (const [, href] of html.matchAll(/href="\/([^"]*)"/g)) {
    if (!pages.has(href || "index.html")) { console.error(`${page}: broken link /${href}`); broken++; }
  }
}
process.exit(broken ? 1 : 0);
JS
git add -A; commit cy "Add a link checker"
sed -i 's#<p>We make things.</p>#<p>We make things that last.</p>\n<a href="/about.html">About us</a>#' src/pages/index.html
printf '<h1>About Acme</h1>\n<p>Founded in 2019, Acme builds tools for teams.</p>\n' > src/pages/about.html; git add -A; commit bob "Add the about page"

git checkout -q -b feature/dark-mode
printf '@media (prefers-color-scheme: dark) {\n  body { background: #111; color: #eee; }\n}\n' >> public/style.css; commit cy "Support dark mode"
printf 'a { color: #4c8dff; }\n' >> public/style.css; commit cy "Brighter links in dark mode"
git checkout -q main
sed -i 's/function layout(body) {/function layout(body, title = "Acme") {/; s#<title>Acme</title>#<title>${title}</title>#' src/build.js; commit ada "Let pages set their title"
t=$(( t + day )); GIT_AUTHOR_NAME=ada GIT_AUTHOR_EMAIL=ada@example.com GIT_COMMITTER_NAME=ada GIT_COMMITTER_EMAIL=ada@example.com \
  GIT_AUTHOR_DATE="@$t +0000" GIT_COMMITTER_DATE="@$t +0000" git merge -q --no-ff feature/dark-mode -m "Merge branch 'feature/dark-mode'"
git branch -q -d feature/dark-mode
sed -i 's/"version": "0.1.0"/"version": "1.0.0"/' package.json; commit ada "Release 1.0.0"
GIT_COMMITTER_NAME=ada GIT_COMMITTER_EMAIL=ada@example.com git tag -a v1.0.0 -m "First public release"
printf '<h1>Contact</h1>\n<p>hello@acme.example</p>\n' > src/pages/contact.html; git add -A; commit bob "Add a contact page"
sed -i 's#<a href="/about.html">About us</a>#<a href="/about.html">About us</a> · <a href="/contact.html">Contact</a>#' src/pages/index.html; commit bob "Link the contact page"
git remote add origin "$URL"
MERO_TOKEN=ada git push -q origin main v1.0.0 2>/dev/null

git checkout -q -b feature/blog
mkdir -p src/pages/blog; printf '<h1>Blog</h1>\n<ul>\n  <li><a href="/blog/hello.html">Hello, world</a></li>\n</ul>\n' > src/pages/blog/index.html
printf '<h1>Hello, world</h1>\n<p>Our first post.</p>\n' > src/pages/blog/hello.html; git add -A; commit cy "Start a blog"
sed -i 's#for (const name of await readdir(PAGES)) {#for (const name of await readdir(PAGES, { recursive: true })) {\n    if (!name.endsWith(".html")) continue;#' src/build.js; commit cy "Build pages in subfolders"
MERO_TOKEN=cy git push -q origin feature/blog 2>/dev/null
git checkout -q -b fix/typo main && sed -i 's/tools for teams/tools for small teams/' src/pages/about.html && commit bob "Fix wording on the about page" && MERO_TOKEN=bob git push -q origin fix/typo 2>/dev/null

curl -sf -X POST "$BASE/apps/$REPO/intents" -H "Authorization: Bearer cy" -H "Content-Type: application/json" \
  -d '{"method":"openPull","args":{"title":"Add a blog","body":"This adds a **blog** section with a first post.\n\n- `src/pages/blog/` holds the posts\n- the build now walks subfolders\n\nPreview: run `npm run dev` and open /blog/.","base":"refs/heads/main","head":"refs/heads/feature/blog"}}' >/dev/null
curl -sf -X POST "$BASE/apps/$REPO/intents" -H "Authorization: Bearer bob" -H "Content-Type: application/json" \
  -d '{"method":"commentPull","args":{"number":1,"kind":"comment","body":"Nice! Could the index list posts newest first?"}}' >/dev/null
call() { curl -sf -X POST "$BASE/apps/$REPO/intents" -H "Authorization: Bearer $1" -H "Content-Type: application/json" -d "$2" >/dev/null; }
call cy '{"method":"openIssue","args":{"title":"Blog index should list the newest posts first","body":"Right now posts appear in file order.\n\nExpected: newest first, with the date next to each title.","labels":["enhancement","blog"]}}'
call bob '{"method":"openIssue","args":{"title":"The contact email is not a link","body":"`hello@acme.example` on /contact should be a `mailto:` link.","labels":["bug"]}}'
call ada '{"method":"commentIssue","args":{"number":2,"body":"Good catch, small fix."}}'
call ada '{"method":"commentPull","args":{"number":1,"kind":"comment","body":"Should we skip files that start with `_` here too?","path":"src/build.js","line":10}}'
git checkout -q main
sed -i 's#<p>hello@acme.example</p>#<p><a href="mailto:hello@acme.example">hello@acme.example</a></p>#' src/pages/contact.html
commit bob "Make the contact email a link, fixes #2"
MERO_TOKEN=bob git push -q origin main 2>/dev/null
curl -sf -X POST "$BASE/apps/$REPO/intents" -H "Authorization: Bearer ada" -H "Content-Type: application/json" \
  -d '{"method":"setProtected","args":{"name":"refs/heads/main","protected":true}}' >/dev/null
echo "seeded $URL"
