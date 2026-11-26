#!/usr/bin/env python3
"""git-remote-mero: git remote helper for repositories hosted as Calimero apps.

Git runs this program for every remote whose URL starts with ``mero://`` (or ``mero::``)
and talks to it over stdin/stdout (see ``gitremote-helpers(7)``). It implements three
capabilities:

* ``list``: the app's ``refs`` view, as git's ref advertisement;
* ``fetch``: the packs the app's manifest lists that this clone has not seen yet, downloaded as
  blobs and indexed with ``git index-pack``;
* ``push``: ``git pack-objects`` for the new objects, uploaded as blobs, then one ``push`` call
  that moves every ref atomically (compare-and-swap on the cluster).

URLs: ``mero://HOST:PORT/APP`` speaks plain HTTP to HOST:PORT, which is either the prototype's
``devserver`` or ``meroctl proxy`` (loopback only; the proxy attests the node and seals every
request). ``mero::http://HOST:PORT/APP`` is the same thing spelled with git's ``::`` form.

Credentials: ``MERO_TOKEN``, then ``git config mero.token``, then ``git credential fill``
for the remote's host (protocol ``mero``). The devserver takes ``Bearer <account>``; behind
``meroctl proxy`` no token is needed (the proxy holds the session).

Public repositories: with a public link's token (``mero://HOST:PORT/APP?link=TOKEN``,
``MERO_LINK`` or ``git config mero.link``) the helper reads as an anonymous visitor. It signs
``Bearer vis1.<token>.<key>.<at>.<signature>`` on every request with a per-machine Ed25519
key (``~/.config/git-mero/visitor.key``), lists refs and packs through the app's public views,
and downloads packs with the time-limited grants the app hands out. A visitor cannot push.

Standard library only, Python 3.8+.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from pathlib import Path

PACK_LIMIT = "40m"  # one blob holds at most 47 MiB
VERIFIED_PACK_LIMIT = "15m"  # a sealed file of at most 16 MiB goes up in one request
VERIFY_TIMEOUT = 900  # seconds: a compute run's longest wall clock
MAX_BLOB = 47 * 1024 * 1024  # the node's blob limit (413 TOO_LARGE above it)
ARGS_BUDGET = 384 * 1024  # commit metadata per call: the node refuses arguments over 512 KiB (413 ARGS_TOO_LARGE)
SUBJECT_CHARS = 200  # the app keeps 200 characters of a subject; sending more only costs argument bytes
APP_ID = re.compile(r"^(?:[A-Za-z0-9_-]{22}|[0-9a-f]{64})$")  # what a node's /apps/{app} routes take


def log(msg: str) -> None:
    sys.stderr.write(f"mero: {msg}\n")
    sys.stderr.flush()


class MeroError(Exception):
    pass


# --------------------------------------------------------------------------- remote access


class Remote:
    """The app's HTTP routes, as the node (or the devserver, or meroctl proxy) serves them."""

    def __init__(self, url: str):
        if url.startswith("mero::"):
            url = url[len("mero::"):]
        parsed = urllib.parse.urlparse(url)
        if parsed.scheme == "mero":
            parsed = parsed._replace(scheme="http")
        if parsed.scheme not in ("http", "https"):
            raise MeroError(f"unsupported URL {url!r}: use mero://HOST:PORT/APP")
        query = urllib.parse.parse_qs(parsed.query)
        self.link = (query.get("link") or [None])[0] or os.environ.get("MERO_LINK") or git_config("mero.link")
        parts = [p for p in parsed.path.split("/") if p]
        if not parts:
            raise MeroError(f"URL {url!r} names no app: use mero://HOST:PORT/APP")
        self.app = parts[-1]
        self.base = f"{parsed.scheme}://{parsed.netloc}"
        self.host = parsed.netloc
        self._token = None
        self._app_id = None

    def app_id(self) -> str:
        """The app id for the node's `/apps/{app}` routes. A node takes only an id there (an
        alias gets `404 no such app`), so a name that is not id-shaped is looked up as one of
        the caller's aliases (`GET /auth/aliases/{alias}`); where there is no such alias (the
        devserver, whose repos are names), the name is used as given."""
        if self._app_id is None:
            self._app_id = self.app
            if not APP_ID.match(self.app) and not self.link:
                try:
                    found = json.loads(self._request("GET", f"/auth/aliases/{urllib.parse.quote(self.app, safe='')}"))
                    self._app_id = found.get("appId") or self.app
                except (MeroError, ValueError, AttributeError):
                    pass
        return self._app_id

    # -- auth

    def token(self) -> str | None:
        if self.link:
            return visitor_credential(self.link)
        if self._token is not None:
            return self._token or None
        tok = os.environ.get("MERO_TOKEN") or git_config("mero.token")
        if not tok and os.environ.get("MERO_NO_CREDENTIAL_HELPER") != "1":
            tok = credential("fill", self.host)
        self._token = tok or ""
        return tok or None

    # -- transport

    def _request(self, method: str, path: str, body: bytes | None = None, ctype: str | None = None,
                 credential: bool = True):
        req = urllib.request.Request(self.base + path, data=body, method=method)
        if ctype:
            req.add_header("Content-Type", ctype)
        tok = self.token() if credential else None
        if tok:
            req.add_header("Authorization", f"Bearer {tok}")
        try:
            with urllib.request.urlopen(req, timeout=300) as resp:
                return resp.read()
        except urllib.error.HTTPError as e:
            raw = e.read()
            try:
                err = json.loads(raw)
                detail = err.get("details") or {}
                code = detail.get("code") or err.get("error")
                fields = detail.get("fields")  # an app error's own fields (APP_ERROR)
                extra = f" {json.dumps(fields)}" if fields else ""
                msg = f"{e.code} {code}: {err.get('message', '')}{extra}".strip()
            except (ValueError, AttributeError):
                msg = f"{e.code} {raw[:200]!r}"
            raise MeroError(msg) from None
        except urllib.error.URLError as e:
            raise MeroError(f"cannot reach {self.base}: {e.reason}") from None

    def call(self, method: str, args: dict, retry: bool = True):
        """A logged call. It carries an idempotency key, so when the node answers 503 or the
        answer is lost it is sent again with the same key: a call that did commit is answered
        from its record instead of running twice (a retried push would otherwise see its own
        refs and answer `fetch first`)."""
        body = json.dumps({"method": method, "args": args, "idempotencyKey": f"git-mero-{uuid.uuid4().hex}"}).encode()
        delay = 0.2
        for attempt in range(6 if retry else 1):
            try:
                out = json.loads(self._request("POST", f"/apps/{self.app_id()}/intents", body, "application/json"))
                return out.get("result")
            except MeroError as e:
                transient = str(e).startswith("503") or str(e).startswith("cannot reach")
                if not transient or attempt == 5 or not retry:
                    raise
                time.sleep(delay)
                delay = min(delay * 2, 2.0)

    def view(self, method: str, args: dict | None = None):
        body = json.dumps({"method": method, "args": args or {}}).encode()
        out = json.loads(self._request("POST", f"/apps/{self.app_id()}/views", body, "application/json"))
        return out.get("result")

    def upload(self, data: bytes, ctype: str) -> str:
        blob_id = hashlib.sha256(data).hexdigest()
        if len(data) > MAX_BLOB:
            # The node answers 413; meroctl proxy drops a body over 64 MiB without reading it.
            raise MeroError(f"a blob is limited to 47 MiB; this one is {len(data) // (1024 * 1024)} MiB")
        out = self._request("POST", f"/apps/{self.app_id()}/blobs", data, ctype)
        try:
            got = json.loads(out).get("id")
        except (ValueError, AttributeError):
            got = None
        if got is not None and got != blob_id:
            raise MeroError(f"the node stored the blob as {got}, not its SHA-256 {blob_id}")
        return blob_id

    def upload_file(self, data: bytes) -> str:
        """A sealed file of the app (readable only inside its compute runs); returns its id."""
        out = json.loads(self._request("POST", f"/apps/{self.app_id()}/files", data, "application/octet-stream"))
        return out["id"]

    def download(self, blob_id: str, grant: str | None = None) -> bytes:
        if grant:
            # A grant downloads with no credential (a visitor may not use the blob routes).
            path = f"/apps/{self.app_id()}/blobs/{blob_id}?grant={urllib.parse.quote(grant, safe='')}"
            data = self._request("GET", path, credential=False)
        else:
            data = self._request("GET", f"/apps/{self.app_id()}/blobs/{blob_id}")
        if hashlib.sha256(data).hexdigest() != blob_id:
            raise MeroError(f"blob {blob_id} does not match its id")
        return data


# --------------------------------------------------------------------------- visitors


def visitor_seed() -> bytes:
    """This machine's visitor key (32 random bytes), made on first use."""
    path = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")) / "git-mero" / "visitor.key"
    try:
        return bytes.fromhex(path.read_text().strip())
    except (OSError, ValueError):
        seed = os.urandom(32)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(seed.hex())
        path.chmod(0o600)
        return seed


def visitor_credential(token: str) -> str:
    """`vis1.<token>.<key>.<at>.<sig>`: the visitor's key signs
    `"calimero.visitor.v1\0" || link || 0 || key || 0 || at`, where `link` is the token's
    public key (Ed25519, seed SHA-256("calimero.public-link.v1\0" || token))."""
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import ed25519

    seed = visitor_seed()
    key = ed25519.public_key(seed).hex()
    link = ed25519.public_key(hashlib.sha256(b"calimero.public-link.v1\0" + token.encode()).digest()).hex()
    at = str(int(time.time()))
    msg = b"calimero.visitor.v1\0" + link.encode() + b"\0" + key.encode() + b"\0" + at.encode()
    return f"vis1.{token}.{key}.{at}.{ed25519.sign(seed, msg).hex()}"


# --------------------------------------------------------------------------- git plumbing


def git(*args: str, input: bytes | None = None, check: bool = True) -> bytes:
    proc = subprocess.run(["git", *args], input=input, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if check and proc.returncode != 0:
        raise MeroError(f"git {' '.join(args)} failed: {proc.stderr.decode(errors='replace').strip()}")
    return proc.stdout


def git_config(key: str) -> str | None:
    out = subprocess.run(["git", "config", "--get", key], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    val = out.stdout.decode().strip()
    return val or None


def credential(action: str, host: str, password: str | None = None) -> str | None:
    text = f"protocol=mero\nhost={host}\n" + (f"password={password}\n" if password else "") + "\n"
    try:
        proc = subprocess.run(
            ["git", "credential", action], input=text.encode(), stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            timeout=120,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    for line in proc.stdout.decode().splitlines():
        if line.startswith("password="):
            return line[len("password="):]
    return None


def has_object(oid: str) -> bool:
    return subprocess.run(["git", "cat-file", "-e", oid], stderr=subprocess.DEVNULL).returncode == 0


def rev_parse(rev: str) -> str:
    return git("rev-parse", "--verify", rev).decode().strip()


# --------------------------------------------------------------------------- local state


class State:
    """What this clone has fetched: the manifest epoch and the next position in it."""

    def __init__(self, remote_name: str, app: str):
        gitdir = Path(os.environ.get("GIT_DIR", ".git"))
        safe = "".join(c if c.isalnum() or c in "-_." else "_" for c in remote_name)
        self.path = gitdir / "mero" / safe / "state.json"
        self.app = app
        self.epoch, self.next = 0, 0
        try:
            data = json.loads(self.path.read_text())
            if data.get("app") == app:
                self.epoch, self.next = int(data["epoch"]), int(data["next"])
        except (OSError, ValueError, KeyError):
            pass

    def save(self) -> None:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.path.write_text(json.dumps({"app": self.app, "epoch": self.epoch, "next": self.next}))


# --------------------------------------------------------------------------- operations


def list_refs(remote: Remote) -> tuple[list[str], dict[str, str]]:
    view = remote.view("refs")
    refs = {r["name"]: r["oid"] for r in view["refs"]}
    lines = [f"{oid} {name}" for name, oid in sorted(refs.items())]
    # Tells git the repository's object format, so a clone of a SHA-256 repository is one too.
    if any(len(oid) == 64 for oid in refs.values()):
        lines.insert(0, ":object-format sha256")
    if view["head"] in refs:
        lines.append(f"@{view['head']} HEAD")
    return lines, refs


def fetch_packs(remote: Remote, state: State, wanted: list[str], progress: bool) -> None:
    if wanted and all(has_object(o) for o in wanted):
        # Everything asked for is here already (e.g. after a compaction): just catch up.
        info = remote.view("packsSince", {"epoch": state.epoch, "from": state.next})
        state.epoch, state.next = info["epoch"], info["total"]
        state.save()
        return
    while True:
        # A visitor lists packs with download grants; an account uses the blob routes.
        info = remote.view("packLinks" if remote.link else "packsSince", {"epoch": state.epoch, "from": state.next})
        if info["epoch"] != state.epoch and progress:
            log(f"pack manifest was compacted (epoch {info['epoch']}); fetching it again")
        packs = info["packs"]
        for p in packs:
            if progress:
                log(f"pack {p['index'] + 1}/{info['total']} ({int(p['size']) // 1024} KiB)")
            data = remote.download(p["pack"], p.get("packGrant"))
            git("index-pack", "--stdin", "--fix-thin", input=data)
            state.epoch, state.next = info["epoch"], p["index"] + 1
            state.save()
        if not packs:
            state.epoch, state.next = info["epoch"], info["total"]
            state.save()
            return
        if state.next >= info["total"]:
            return


def commits_between(new_tips: list[str], exclude: list[str]) -> list[dict]:
    if not new_tips:
        return []
    fmt = "%H%x00%P%x00%an%x00%ae%x00%at%x00%s%x1e"
    out = git("log", f"--format={fmt}", *new_tips, "--not", *exclude, "--").decode("utf-8", errors="replace")
    commits = []
    for rec in out.split("\x1e"):
        rec = rec.strip("\n")
        if not rec:
            continue
        oid, parents, an, ae, at, subject = rec.split("\x00")
        commits.append({
            "oid": oid, "parents": parents.split(), "author": an[:SUBJECT_CHARS], "email": ae[:SUBJECT_CHARS],
            "time": str(int(at or 0)), "subject": subject[:SUBJECT_CHARS],
        })
    return commits


def build_packs(new_tips: list[str], exclude: list[str], tmp: Path, limit: str = PACK_LIMIT) -> list[Path]:
    """Self-contained packs (no thin deltas) of everything reachable from `new_tips` but not
    from `exclude`, split at PACK_LIMIT. Returns the .pack paths (each with its .idx)."""
    revs = "".join(f"{t}\n" for t in new_tips) + "".join(f"^{t}\n" for t in exclude)
    out = git("pack-objects", "--revs", f"--max-pack-size={limit}", "-q", str(tmp / "p"), input=revs.encode())
    paths = []
    for h in out.decode().split():
        pack = tmp / f"p-{h}.pack"
        if pack.stat().st_size > 32:  # header + trailer only: no objects
            paths.append(pack)
    return paths


def wait_for_verdict(remote: Remote, op: dict, progress: bool) -> dict:
    """Polls a verified push or compaction until the verifier's verdict is in."""
    started, last = time.monotonic(), 0.0
    delay = 0.3
    while op["state"] == "verifying":
        if time.monotonic() - started > VERIFY_TIMEOUT:
            raise MeroError(f"verification of operation {op['id']} is still running after {VERIFY_TIMEOUT} s; "
                            f"check later with: git mero op {op['id']}")
        if progress and time.monotonic() - last > 5:
            log(f"waiting for the cluster to verify the push (operation {op['id']})")
            last = time.monotonic()
        time.sleep(delay)
        delay = min(delay * 1.5, 2.0)
        op = remote.view("opStatus", {"id": op["id"]})
    return op


def submit_push(remote: Remote, updates: list[dict], progress: bool) -> dict:
    """Packs, uploads and applies ref updates: `{ok, refs: [{name, status}]}`.

    With verification off: one `push` call (the app trusts the pusher's commit metadata).
    With it on: the packs also go up as sealed files, `proposePush` hands them to a verifier
    (a compute run on a job node), and the refs move only after its verdict.
    """
    remote_refs = {r["name"]: r["oid"] for r in remote.view("refs")["refs"]}
    new_tips = [u["new"] for u in updates if u["new"]]
    exclude = sorted(oid for oid in set(remote_refs.values()) if has_object(oid))
    commits = commits_between(new_tips, exclude)
    settings = remote.view("settings")
    verified = settings.get("verification", "off") != "off"
    with tempfile.TemporaryDirectory(prefix="mero-push-") as tmpdir:
        packs = build_packs(new_tips, exclude, Path(tmpdir), VERIFIED_PACK_LIMIT if verified else PACK_LIMIT) if new_tips else []
        if verified and (packs or commits):
            pack_ins = []
            for pack in packs:
                if progress:
                    log(f"uploading {pack.name} ({pack.stat().st_size // 1024} KiB) and its sealed copy for verification")
                data = pack.read_bytes()
                pack_ins.append({
                    "pack": remote.upload(data, "application/x-git-packed-objects"),
                    "idx": remote.upload(pack.with_suffix(".idx").read_bytes(), "application/x-git-packed-objects-toc"),
                    "file": remote.upload_file(data),
                })
            op = wait_for_verdict(remote, remote.call("proposePush", {"packs": pack_ins, "updates": updates}), progress)
            if op["state"] == "accepted":
                return {"ok": True, "refs": [{"name": u["name"], "status": "ok"} for u in updates]}
            if op["refs"] and any(r["status"] not in ("ok", "atomic push failed") for r in op["refs"]):
                return {"ok": False, "refs": op["refs"]}
            reason = f"verification refused: {op['reason']}"
            return {"ok": False, "refs": [{"name": u["name"], "status": reason} for u in updates]}
        pack_ins = []
        for pack in packs:
            if progress:
                log(f"uploading {pack.name} ({pack.stat().st_size // 1024} KiB)")
            pack_ins.append({
                "pack": remote.upload(pack.read_bytes(), "application/x-git-packed-objects"),
                "idx": remote.upload(pack.with_suffix(".idx").read_bytes(), "application/x-git-packed-objects-toc"),
            })
    if verified:
        commits = []  # ref-only updates in verified mode: the targets are already verified
    # The node refuses a call whose arguments are over 512 KiB, so the metadata goes ahead in
    # `stageCommits` calls of at most ARGS_BUDGET bytes each, and the push call carries the rest.
    while len(json.dumps(commits)) > ARGS_BUDGET:
        size, n = 2, 0
        while n < len(commits) and size + len(json.dumps(commits[n])) + 1 <= ARGS_BUDGET:
            size += len(json.dumps(commits[n])) + 1
            n += 1
        chunk, commits = commits[:max(n, 1)], commits[max(n, 1):]
        remote.call("stageCommits", {"commits": chunk})
    return remote.call("push", {"packs": pack_ins, "commits": commits, "updates": updates})


def push(remote: Remote, specs: list[str], progress: bool) -> list[str]:
    if remote.link:
        reason = "read-only: a public link reads; push with an account"
        return [f"error {spec.lstrip('+').partition(':')[2]} {reason}" for spec in specs]
    _, remote_refs = list_refs(remote)
    updates = []
    for spec in specs:
        force = spec.startswith("+")
        src, _, dst = spec.lstrip("+").partition(":")
        new = rev_parse(src) if src else None
        updates.append({"name": dst, "old": remote_refs.get(dst), "new": new, "force": force})
    result = submit_push(remote, updates, progress)
    lines = []
    for r in result["refs"]:
        lines.append(f"ok {r['name']}" if r["status"] == "ok" else f"error {r['name']} {r['status']}")
    if result["ok"]:
        tok = remote.token()
        if tok and not os.environ.get("MERO_TOKEN") and not git_config("mero.token"):
            credential("approve", remote.host, tok)
    return lines


# --------------------------------------------------------------------------- protocol loop


def main(argv: list[str]) -> int:
    if len(argv) < 3:
        sys.stderr.write("usage: git-remote-mero <remote> <url>\n")
        return 2
    remote_name, url = argv[1], argv[2]
    try:
        remote = Remote(url)
    except MeroError as e:
        log(str(e))
        return 1
    state = State(remote_name, remote.app)
    progress = True
    stdin, stdout = sys.stdin, sys.stdout

    def out(text: str) -> None:
        stdout.write(text)
        stdout.flush()

    try:
        while True:
            line = stdin.readline()
            if not line:
                return 0
            line = line.rstrip("\n")
            if line == "":
                return 0
            if line == "capabilities":
                out("fetch\npush\noption\nobject-format\n\n")
            elif line.startswith("option "):
                _, name, value = (line.split(" ", 2) + [""])[:3]
                if name == "progress":
                    progress = value == "true"
                    out("ok\n")
                elif name in ("verbosity", "object-format"):
                    out("ok\n")
                else:
                    out("unsupported\n")
            elif line in ("list", "list for-push"):
                lines, _ = list_refs(remote)
                out("".join(f"{l}\n" for l in lines) + "\n")
            elif line.startswith("fetch "):
                wanted = []
                while line.startswith("fetch "):
                    wanted.append(line.split()[1])
                    line = stdin.readline().rstrip("\n")
                fetch_packs(remote, state, wanted, progress)
                out("\n")
            elif line.startswith("push "):
                specs = []
                while line.startswith("push "):
                    specs.append(line[len("push "):])
                    line = stdin.readline().rstrip("\n")
                out("".join(f"{l}\n" for l in push(remote, specs, progress)) + "\n")
            else:
                log(f"unknown command {line!r}")
                return 1
    except MeroError as e:
        log(str(e))
        return 1
    except BrokenPipeError:
        return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
