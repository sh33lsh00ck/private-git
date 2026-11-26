#!/usr/bin/env python3
"""git-mero: repository administration for mero:// remotes (`git mero <command>`).

    git mero settings [REMOTE]             protection, writers, pack and commit counts
    git mero protect BRANCH [REMOTE]       no force-push, no delete (admins)
    git mero unprotect BRANCH [REMOTE]
    git mero writers [ACCOUNT...] [--remote REMOTE]   who may push besides admins (none: every member)
    git mero head BRANCH [REMOTE]          the branch HEAD points at (admins)
    git mero compact [REMOTE]              repack the server's pack manifest into one pack
    git mero activity [REMOTE]             recent pushes
    git mero verification off|compute|external [--max-object-bytes N] [--remote REMOTE]
                                           check every push on the cluster before refs move (admins)
    git mero op ID [REMOTE]                a verified push's or compaction's state
    git mero visibility private|internal|public [REMOTE]
                                           who may read: members, any signed-in account, or anyone with a public link
    git mero public-link [REMOTE]          make a public link (devserver; on a cluster: meroctl, with a passkey)
    git mero serve --remote-base mero://HOST:PORT [--listen 127.0.0.1:7880] [--cache DIR]
                                           smart-HTTP bridge: http://127.0.0.1:7880/REPO.git for stock git

REMOTE defaults to `origin`.
"""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from git_remote_mero import PACK_LIMIT, VERIFIED_PACK_LIMIT, MeroError, Remote, git, log, wait_for_verdict  # noqa: E402


def remote_for(name: str) -> Remote:
    url = subprocess.run(["git", "remote", "get-url", name], stdout=subprocess.PIPE, text=True).stdout.strip()
    if not url:
        raise MeroError(f"no remote named {name!r}")
    return Remote(url)


def full_branch(name: str) -> str:
    return name if name.startswith("refs/") else f"refs/heads/{name}"


def compact(remote_name: str) -> None:
    remote = remote_for(remote_name)
    git("fetch", "-q", remote_name)
    packs, start = [], 0
    epoch = remote.view("settings")["epoch"]
    while True:
        info = remote.view("packsSince", {"epoch": epoch, "from": start})
        packs.extend(info["packs"])
        start = len(packs)
        if start >= info["total"] or not info["packs"]:
            break
    settings = remote.view("settings")
    verified = settings["verification"] != "off"
    baseline = verified and not settings["verifiedBaseline"]
    if not packs or (len(packs) < 2 and not baseline):
        print("nothing to compact")
        return
    refs = remote.view("refs")["refs"]
    tips = sorted({r["oid"] for r in refs})
    with tempfile.TemporaryDirectory(prefix="mero-compact-") as tmpdir:
        tmp = Path(tmpdir)
        # Split like a push: one blob holds at most 47 MiB (a sealed file sent in one request
        # 16 MiB), so a large repository repacks into several self-contained packs.
        limit = VERIFIED_PACK_LIMIT if verified else PACK_LIMIT
        out = git("pack-objects", "--revs", f"--max-pack-size={limit}", "-q", str(tmp / "p"),
                  input="".join(f"{t}\n" for t in tips).encode())
        repacked = [tmp / f"p-{h}.pack" for h in out.decode().split()]
        if len(repacked) >= len(packs) and not baseline:
            print(f"nothing to compact ({len(packs)} packs repack into {len(repacked)})")
            return
        new, size_kib = [], 0
        for pack in repacked:
            data = pack.read_bytes()
            size_kib += len(data) // 1024
            entry = {
                "pack": remote.upload(data, "application/x-git-packed-objects"),
                "idx": remote.upload(pack.with_suffix(".idx").read_bytes(), "application/x-git-packed-objects-toc"),
            }
            if verified:
                entry["file"] = remote.upload_file(data)
            new.append(entry)
    replaces = [p["pack"] for p in packs]
    if not verified:
        epoch = remote.call("compact", {"replaces": replaces, "packs": new})
        print(f"compacted {len(packs)} packs into {len(new)} ({size_kib} KiB); epoch {epoch}")
        return
    op = wait_for_verdict(remote, remote.call("proposeCompact", {"replaces": replaces, "packs": new}), progress=True)
    if op["state"] != "accepted":
        raise MeroError(f"compaction refused: {op['reason']}")
    what = "verified baseline" if baseline else "verified compaction"
    print(f"{what}: {len(packs)} pack(s) into {len(new)} ({size_kib} KiB), epoch {remote.view('settings')['epoch']}")


def main(argv: list[str]) -> int:
    if len(argv) < 2 or argv[1] in ("-h", "--help"):
        print(__doc__)
        return 0
    cmd, rest = argv[1], argv[2:]
    if cmd == "serve":
        from git_mero_bridge import main as bridge_main

        return bridge_main(["git mero serve", *rest])
    try:
        if cmd == "settings":
            print(json.dumps(remote_for(rest[0] if rest else "origin").view("settings"), indent=2))
        elif cmd in ("protect", "unprotect"):
            remote = remote_for(rest[1] if len(rest) > 1 else "origin")
            remote.call("setProtected", {"name": full_branch(rest[0]), "protected": cmd == "protect"})
            print(f"{cmd}ed {full_branch(rest[0])}")
        elif cmd == "head":
            remote = remote_for(rest[1] if len(rest) > 1 else "origin")
            remote.call("setHead", {"name": full_branch(rest[0])})
        elif cmd == "writers":
            name = "origin"
            if "--remote" in rest:
                i = rest.index("--remote")
                name = rest[i + 1]
                rest = rest[:i] + rest[i + 2:]
            remote_for(name).call("setWriters", {"accounts": rest})
            print("writers:", ", ".join(rest) or "(every member)")
        elif cmd == "verification":
            name, max_bytes = "origin", None
            if "--remote" in rest:
                i = rest.index("--remote"); name = rest[i + 1]; rest = rest[:i] + rest[i + 2:]
            if "--max-object-bytes" in rest:
                i = rest.index("--max-object-bytes"); max_bytes = rest[i + 1]; rest = rest[:i] + rest[i + 2:]
            if len(rest) != 1:
                print(__doc__)
                return 2
            remote_for(name).call("setVerification", {"mode": rest[0], "maxObjectBytes": max_bytes})
            print(f"verification: {rest[0]}")
        elif cmd == "visibility":
            if not rest:
                print(__doc__)
                return 2
            remote_for(rest[1] if len(rest) > 1 else "origin").call("setVisibility", {"visibility": rest[0]})
            print(f"visibility: {rest[0]}")
        elif cmd == "public-link":
            remote = remote_for(rest[0] if rest else "origin")
            try:
                out = json.loads(remote._request("POST", f"/apps/{remote.app_id()}/public-links", b"{}", "application/json"))
            except MeroError as e:
                if "412" in str(e) or "CONFIRM" in str(e):
                    raise MeroError("a node asks for a passkey to make a public link: use the console, or "
                                    "meroctl raw POST /apps/APP/public-links with --dev-passkey") from None
                raise
            print(f"link:  {out['link']}\ntoken: {out['token']}  (shown once)")
            print(f"clone: git clone \"mero://{remote.host}/{remote.app}?link={out['token']}\"")
        elif cmd == "op":
            print(json.dumps(remote_for(rest[1] if len(rest) > 1 else "origin").view("opStatus", {"id": int(rest[0])}), indent=2))
        elif cmd == "compact":
            compact(rest[0] if rest else "origin")
        elif cmd == "activity":
            for p in remote_for(rest[0] if rest else "origin").view("activity", {"limit": 20}):
                refs = ", ".join(u["name"].replace("refs/heads/", "") for u in p["updates"])
                print(f"#{p['index']} {p['pusher']}: {refs} ({p['commits']} new commits)")
        else:
            print(__doc__)
            return 2
    except MeroError as e:
        log(str(e))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
