#!/usr/bin/env python3
"""git-mero-bridge: a loopback smart-HTTP bridge for mero:// repositories.

Some tools (IDEs, CI systems) only take http(s) git URLs. This serves

    http://127.0.0.1:7880/REPO.git   ->   mero://HOST:PORT/REPO

to stock git, with no remote helper installed on the client side:

    git mero serve --remote-base mero://127.0.0.1:7878 [--listen 127.0.0.1:7880] [--cache DIR]
    git clone http://bob@127.0.0.1:7880/website.git

How it works. Each repository has a bare mirror under the cache directory
(default ``~/.cache/git-mero-bridge/<host>/<repo>.git``) whose ``origin`` is the mero:// URL.
``git http-backend`` serves the mirror as a CGI. Before a ref advertisement the mirror is
synced from origin with ``git-remote-mero`` (it is skipped when the mirror's refs already
match the app's ``refs`` view). A push lands in the mirror's ``pre-receive`` hook, which hands
the received updates on to the app in one ``push`` call, with the client's old values as the
compare-and-swap: the app's log decides, and the bridge adds no consistency rules of its own.
If the app refuses, the hook fails and its reason reaches the client as ``remote: ...``.

Accounts: HTTP Basic auth. The account is the username (or, with an empty username, the
password) and goes to the app as the helper's MERO_TOKEN. With no credentials the bridge
answers 401 so git asks its credential helper.

Security: it binds loopback, refuses a Host header that is not loopback, and refuses browser
requests (an ``Origin`` or ``Sec-Fetch-Site`` header), as ``meroctl proxy`` does. It logs the
method, the path and the status, nothing else.

Standard library only, Python 3.8+.
"""

from __future__ import annotations

import argparse
import base64
import contextlib
import fcntl
import ipaddress
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from git_remote_mero import MeroError, Remote, submit_push  # noqa: E402

ZERO = "0" * 40
REPO_RE = re.compile(r"^[A-Za-z0-9_][A-Za-z0-9._-]*$")
ENDPOINTS = ("info/refs", "git-upload-pack", "git-receive-pack")
SERVICES = ("git-upload-pack", "git-receive-pack")


def log(msg: str) -> None:
    sys.stderr.write(f"{time.strftime('%H:%M:%S')} {msg}\n")
    sys.stderr.flush()


# --------------------------------------------------------------------------- mirrors


class Bridge:
    def __init__(self, remote_base: str, cache: Path):
        base = remote_base.rstrip("/")
        parsed = urllib.parse.urlparse(base[len("mero::"):] if base.startswith("mero::") else base)
        if parsed.scheme not in ("mero", "http", "https") or not parsed.netloc:
            raise SystemExit(f"--remote-base {remote_base!r}: expected mero://HOST:PORT")
        self.remote_base = base
        self.root = cache / re.sub(r"[^A-Za-z0-9._-]", "_", parsed.netloc)
        self.root.mkdir(parents=True, exist_ok=True)
        self._locks: dict[str, threading.Lock] = {}
        self._locks_guard = threading.Lock()
        # git-remote-mero must be on PATH for the mirrors' `git fetch origin`.
        self.bin = Path(tempfile.mkdtemp(prefix="git-mero-bridge-bin-"))
        (self.bin / "git-remote-mero").symlink_to(HERE / "git_remote_mero.py")

    def close(self) -> None:
        shutil.rmtree(self.bin, ignore_errors=True)

    def origin(self, repo: str) -> str:
        return f"{self.remote_base}/{repo}"

    def env(self, account: str) -> dict:
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_") and k != "MERO_TOKEN"}
        env.update({
            "PATH": f"{self.bin}{os.pathsep}{os.environ.get('PATH', '')}",
            "MERO_TOKEN": account,
            "MERO_NO_CREDENTIAL_HELPER": "1",
            "GIT_TERMINAL_PROMPT": "0",
        })
        return env

    @contextlib.contextmanager
    def lock(self, repo: str):
        """One request at a time per mirror: a thread lock in this process, plus flock so two
        bridges sharing a cache directory do not corrupt a mirror either."""
        with self._locks_guard:
            tlock = self._locks.setdefault(repo, threading.Lock())
        with tlock:
            with open(self.root / f".{repo}.lock", "w") as fh:
                fcntl.flock(fh, fcntl.LOCK_EX)
                try:
                    yield
                finally:
                    fcntl.flock(fh, fcntl.LOCK_UN)

    def mirror(self, repo: str, env: dict) -> Path:
        path = self.root / f"{repo}.git"
        if (path / "HEAD").exists():
            return path
        tmp = Path(tempfile.mkdtemp(prefix=f".{repo}-", dir=self.root))
        run = lambda *a: subprocess.run(["git", "-C", str(tmp), *a], env=env, check=True,  # noqa: E731
                                        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        run("init", "-q", "--bare")
        run("remote", "add", "origin", self.origin(repo))
        run("config", "http.receivepack", "true")
        run("config", "receive.fsckObjects", "true")
        run("config", "gc.auto", "0")
        run("config", "receive.autogc", "false")
        hook = tmp / "hooks" / "pre-receive"
        hook.write_text(f"#!/bin/sh\nexec '{sys.executable}' '{HERE / 'git_mero_bridge.py'}' --pre-receive\n")
        hook.chmod(0o755)
        tmp.rename(path)
        return path

    def sync(self, repo: str, path: Path, account: str, env: dict) -> None:
        """Bring the mirror's refs and HEAD up to date with the app's log."""
        remote = Remote(self.origin(repo))
        remote._token = account
        view = remote.view("refs")
        want = {r["name"]: r["oid"] for r in view["refs"]}
        out = subprocess.run(["git", "-C", str(path), "for-each-ref", "--format=%(objectname) %(refname)"],
                             env=env, check=True, stdout=subprocess.PIPE, text=True).stdout
        have = dict(reversed(l.split(" ", 1)) for l in out.splitlines() if l)
        if have != want:
            proc = subprocess.run(
                ["git", "-C", str(path), "fetch", "-q", "--prune", "--no-tags", "origin",
                 "+refs/heads/*:refs/heads/*", "+refs/tags/*:refs/tags/*"],
                env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            if proc.returncode != 0:
                raise MeroError(proc.stderr.strip().replace("mero: ", "") or "fetch from origin failed")
        head = view.get("head")
        if head and head.startswith("refs/heads/"):
            subprocess.run(["git", "-C", str(path), "symbolic-ref", "HEAD", head], env=env, check=True)


# --------------------------------------------------------------------------- HTTP


def is_loopback_host(host: str) -> bool:
    host = host.strip()
    if host.startswith("["):
        name = host[1:host.find("]")] if "]" in host else host[1:]
    else:
        name = host.rsplit(":", 1)[0] if host.count(":") == 1 else host
    if name.lower() == "localhost":
        return True
    try:
        return ipaddress.ip_address(name).is_loopback
    except ValueError:
        return False


def account_from(header: str | None) -> str | None:
    if not header or not header.lower().startswith("basic "):
        return None
    try:
        user, _, password = base64.b64decode(header[6:].strip()).decode().partition(":")
    except (ValueError, UnicodeDecodeError):
        return None
    account = user or password
    return account if account and re.match(r"^[A-Za-z0-9._@+-]{1,128}$", account) else None


class Handler(BaseHTTPRequestHandler):
    server_version = "git-mero-bridge"
    bridge: Bridge  # set on the class by serve()

    def log_message(self, fmt, *args):  # the default logs the request line and client address
        pass

    def finish_log(self, status: int) -> None:
        log(f"{self.command} {urllib.parse.urlsplit(self.path).path} {status}")

    def plain(self, status: int, text: str, headers: dict | None = None) -> None:
        body = (text + "\n").encode()
        self.send_response(status)
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)
        self.finish_log(status)

    def do_GET(self):
        self.handle_git()

    def do_POST(self):
        self.handle_git()

    def read_body(self, sink) -> int:
        """Copies the request body (Content-Length or chunked) into `sink`; returns its size."""
        size = 0
        if self.headers.get("Transfer-Encoding", "").lower() == "chunked":
            while True:
                line = self.rfile.readline(1024)
                n = int(line.split(b";", 1)[0].strip() or b"0", 16)
                if n == 0:
                    while self.rfile.readline(1024) not in (b"\r\n", b"\n", b""):
                        pass
                    return size
                sink.write(self.rfile.read(n))
                self.rfile.readline(8)
                size += n
        left = int(self.headers.get("Content-Length") or 0)
        while left > 0:
            chunk = self.rfile.read(min(left, 1 << 16))
            if not chunk:
                break
            sink.write(chunk)
            left -= len(chunk)
            size += len(chunk)
        return size

    def handle_git(self):
        if not is_loopback_host(self.headers.get("Host", "")):
            return self.plain(403, "the bridge only answers loopback Host names")
        if self.headers.get("Origin") is not None or self.headers.get("Sec-Fetch-Site") is not None:
            return self.plain(403, "browser requests are refused")
        url = urllib.parse.urlsplit(self.path)
        m = re.match(r"^/([^/]+?)(?:\.git)?/(info/refs|git-upload-pack|git-receive-pack)$", url.path)
        if not m or not REPO_RE.match(m.group(1)):
            return self.plain(404, "not a repository endpoint: use /REPO.git")
        repo, endpoint = m.group(1), m.group(2)
        query = urllib.parse.parse_qs(url.query)
        service = endpoint if endpoint != "info/refs" else (query.get("service") or [""])[0]
        if service not in SERVICES or (endpoint != "info/refs" and self.command != "POST") \
                or (endpoint == "info/refs" and self.command != "GET"):
            return self.plain(403, "only smart HTTP is served")
        account = account_from(self.headers.get("Authorization"))
        if not account:
            return self.plain(401, "credentials required: the username is your account",
                              {"WWW-Authenticate": 'Basic realm="git-mero-bridge"'})

        bridge = self.bridge
        env = bridge.env(account)
        with tempfile.TemporaryFile() as body, bridge.lock(repo):
            length = self.read_body(body) if self.command == "POST" else 0
            body.seek(0)
            try:
                path = bridge.mirror(repo, env)
                if endpoint == "info/refs":
                    bridge.sync(repo, path, account, env)
            except MeroError as e:
                msg = str(e)
                status = 403 if msg.startswith(("401", "403")) else 404 if msg.startswith("404") else 502
                return self.plain(status, f"mero: {msg}")
            except subprocess.CalledProcessError as e:
                return self.plain(502, f"mirror: {e}")
            self.run_cgi(bridge, repo, endpoint, url.query, account, env, body, length)

    def run_cgi(self, bridge, repo, endpoint, query, account, env, body, length):
        env = dict(env)
        env.update({
            "GIT_PROJECT_ROOT": str(bridge.root),
            "GIT_HTTP_EXPORT_ALL": "1",
            "PATH_INFO": f"/{repo}.git/{endpoint}",
            "REQUEST_METHOD": self.command,
            "QUERY_STRING": query,
            "CONTENT_TYPE": self.headers.get("Content-Type", ""),
            "CONTENT_LENGTH": str(length) if self.command == "POST" else "",
            "REMOTE_USER": account,
            "REMOTE_ADDR": self.client_address[0],
            "GATEWAY_INTERFACE": "CGI/1.1",
            "SERVER_PROTOCOL": "HTTP/1.0",
        })
        if self.headers.get("Content-Encoding"):
            env["HTTP_CONTENT_ENCODING"] = self.headers["Content-Encoding"]
        if self.headers.get("Git-Protocol"):
            env["GIT_PROTOCOL"] = self.headers["Git-Protocol"]
        with tempfile.TemporaryFile() as errf:
            proc = subprocess.Popen(["git", "http-backend"], env=env, stdin=body, stdout=subprocess.PIPE,
                                    stderr=errf)
            status, headers = 200, []
            while True:
                line = proc.stdout.readline()
                if not line or line in (b"\r\n", b"\n"):
                    break
                k, _, v = line.decode("latin-1").rstrip("\r\n").partition(":")
                if k.lower() == "status":
                    status = int(v.strip().split()[0])
                else:
                    headers.append((k.strip(), v.strip()))
            self.send_response(status)
            for k, v in headers:
                self.send_header(k, v)
            self.send_header("Connection", "close")
            self.end_headers()
            try:
                shutil.copyfileobj(proc.stdout, self.wfile, 1 << 16)
            except (BrokenPipeError, ConnectionResetError):
                pass
            proc.wait()
            self.finish_log(status)


def serve(listen: str, remote_base: str, cache: Path | None = None) -> int:
    host, _, port = listen.rpartition(":")
    host = host.strip("[]") or "127.0.0.1"
    if not is_loopback_host(host):
        log(f"refusing to listen on {host}: the bridge is loopback only")
        return 2
    cache = cache or Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache") / "git-mero-bridge"
    bridge = Bridge(remote_base, cache)
    Handler.bridge = bridge
    server_class = type("Server", (ThreadingHTTPServer,), {
        "address_family": socket.AF_INET6 if ":" in host else socket.AF_INET, "daemon_threads": True})
    httpd = server_class((host, int(port)), Handler)
    log(f"serving http://{listen}/REPO.git -> {bridge.remote_base}/REPO (mirrors in {bridge.root})")
    sys.stderr.flush()
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        httpd.server_close()
        bridge.close()
    return 0


# --------------------------------------------------------------------------- pre-receive


def pre_receive() -> int:
    """Runs inside the mirror while receive-pack holds the client's objects in quarantine.
    Sends the updates to the app as one push, with the client's old values as the CAS."""

    def say(msg: str) -> None:
        sys.stderr.write(f"mero: {msg}\n")
        sys.stderr.flush()

    lines = [l.split() for l in sys.stdin.read().splitlines() if l.strip()]
    try:
        url = subprocess.run(["git", "config", "remote.origin.url"], stdout=subprocess.PIPE, text=True,
                             check=True).stdout.strip()
        remote = Remote(url)
        updates, new_tips = [], []
        for old, new, name in lines:
            old_v, new_v = (None if old == ZERO else old), (None if new == ZERO else new)
            force = bool(old_v and new_v) and subprocess.run(
                ["git", "merge-base", "--is-ancestor", old_v, new_v]).returncode != 0
            updates.append({"name": name, "old": old_v, "new": new_v, "force": force})
            if new_v:
                new_tips.append(new_v)
        result = submit_push(remote, updates, progress=False)
    except MeroError as e:
        say(str(e))
        return 1
    if result.get("ok"):
        return 0
    for r in result.get("refs", []):
        if r["status"] != "ok":
            say(f"{r['name']}: {r['status']}")
    say("the repository refused the push; nothing was changed")
    return 1


def main(argv: list[str]) -> int:
    if argv[1:2] == ["--pre-receive"]:
        return pre_receive()
    p = argparse.ArgumentParser(prog="git mero serve", description="Serve mero:// repositories over smart HTTP on loopback.")
    p.add_argument("--listen", default="127.0.0.1:7880", help="HOST:PORT (loopback; default 127.0.0.1:7880)")
    p.add_argument("--remote-base", required=True, help="mero://HOST:PORT; REPO.git maps to <base>/REPO")
    p.add_argument("--cache", type=Path, help="mirror directory (default ~/.cache/git-mero-bridge)")
    args = p.parse_args(argv[1:])
    return serve(args.listen, args.remote_base, args.cache)


if __name__ == "__main__":
    sys.exit(main(sys.argv))
