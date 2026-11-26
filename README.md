# Git on Calimero: a prototype

A git host where each repository is a Calimero app instance. You use stock `git clone`,
`git push` and `git pull` (or plain `http://` URLs through a local bridge), and a web UI with
code, history, diffs, blame, search, branches, tags, pull requests with reviews, issues,
activity, insights and settings.

Repositories are **private** (the organization's members), **internal** (any signed-in
account on the cluster) or **public** (anyone with a public link, signed out); writing always
needs a writer.

Pushes can be **verified on the cluster**: a compute run on an attested job node parses the
pushed packs, recomputes every object id and checks nothing is missing before any ref moves,
so a writer cannot break the repository for everyone else.

It is built outside Calimero's repositories, on the public SDK, and it has run on real
Calimero nodes, a job node included ([docs/cluster.md](docs/cluster.md)). The design is in
[docs/git-on-calimero-design.pdf](docs/git-on-calimero-design.pdf).

```
git ─stdin/stdout─▶ git-remote-mero ─HTTP─▶ meroctl proxy ─attested, sealed─▶ cluster ─▶ job node
                       ▲                     (or the devserver, locally)          │      (verifyPacks)
git over http:// ─▶ git mero serve (bridge)                                      git-repo app:
                                                                                  refs, packs, commits,
browser (web/): reads packs itself, checks every id ──────────────────────────▶  PRs, issues, ops
```

## What is in here

| Path | What it is |
| --- | --- |
| `app/` | **The git-repo app** (`calimero:app` component, Rust, `calimero-sdk`). It holds refs, the pack manifest, the commit index, the push log, protected branches, writers, compaction, pull requests (reviews, line comments, required approvals, fast-forward merge) and issues (labels, assignee, closed by `fixes #N`). It also has **verified pushes**: `proposePush` / `proposeCompact`, the `verifyPacks` compute method, its result method, and an external-verifier mode. `src/verify.rs` is the verifier itself. 27 tests (`cargo test`). |
| `helper/git_remote_mero.py` | **`git-remote-mero`**, the git remote helper (Python 3, standard library only). It does `list`, `fetch`, `push` and `object-format` for `mero://` URLs, verified pushes included. With a public link (`mero://HOST/APP?link=TOKEN`) it reads signed out, as a visitor (`ed25519.py` signs its proofs). |
| `helper/git_mero.py` | **`git mero`**: `settings`, `protect`, `writers`, `head`, `visibility`, `public-link`, `verification`, `op`, `compact`, `activity`, `serve`. |
| `helper/git_mero_bridge.py` | **`git mero serve`**: a loopback smart-HTTP bridge, so stock git with **no helper** can use `http://127.0.0.1:7880/REPO.git`. |
| `web/` | **The web UI** (plain ES modules, no build step, no dependencies). Metadata comes from the app's views. File contents come from packs the browser downloads, parses (`.idx` v2, inflate, deltas, SHA-1 and SHA-256) and checks against each object's id. Diffs, blame, search and "Download ZIP" are all computed in the browser. |
| `devserver/` | **A stand-in for a cluster** for local development. It runs the real component on the SDK's test harness behind the node's routes (`intents`, `views`, `blobs`, `files`, `events`). It plays the external verifier with the same code a compute run uses (`--verify`), creates repositories on demand, keeps a journal and replays it on start, and serves `web/`. It does no attestation and no sealing, so keep it on loopback. |
| `scripts/` | The test suites (below), `seed-demo.sh` for a repository to look at, and the cluster scripts. |
| `docs/` | The design document and [cluster.md](docs/cluster.md), which covers running on real nodes. |

## Quick start (local, no cluster)

You need Rust (`rust-toolchain.toml` pins 1.98.0 with `wasm32-wasip2`; rustup installs it),
git, Python 3.8+ and a browser. The first build takes a few minutes: it fetches
`calimero-sdk` from core's git repository and compiles wasmtime.

```sh
# 1. The devserver (accounts: owner, ada (admin), bob and cy (members)).
cd devserver && cargo run --release -- --repo website
#    add --verify to make new repositories verify every push

# 2. In another terminal: the helper on PATH, and a demo repository.
helper/install.sh                  # links git-remote-mero and git-mero into ~/.local/bin
scripts/seed-demo.sh               # three authors, a merged branch, a tag, a pull request with a review comment, issues

# 3. The UI. Pick an account at the top right; make more repositories from the home page.
open http://127.0.0.1:7878/#/r/website
```

Then use git:

```sh
export MERO_TOKEN=bob              # devserver only: the account you act as (a proxy needs none)
git clone mero://127.0.0.1:7878/website
cd website && echo hi >> README.md && git commit -am "Say hi, fixes #1" && git push origin main
#   main is protected in the demo: fast-forwards are fine, force-pushes are refused.
#   "fixes #1" closes issue 1 when the commit reaches the default branch.
git mero settings
git mero compact                   # repack the server's packs
git mero verification external     # (as an admin: MERO_TOKEN=ada) verify every push from now on
```

Or without the helper, through the bridge:

```sh
git mero serve --remote-base mero://127.0.0.1:7878 &      # http://127.0.0.1:7880
git clone http://bob@127.0.0.1:7880/website.git           # the username is the account
```

## Private, internal and public repositories

| Visibility | Who reads | On a cluster |
| --- | --- | --- |
| `private` (the default) | The organization's members | The instance's access: `--grant org` |
| `internal` | Any signed-in account | Also `meroctl instance access APP --grant org --grant anyone` |
| `public` | Anyone with one of the instance's public links, signed out | An admin makes a link: `POST /apps/APP/public-links` with a passkey (`meroctl raw post ... --dev-passkey` on a dev cluster) |

```sh
MERO_TOKEN=ada git mero visibility public
MERO_TOKEN=ada git mero public-link          # devserver: prints the token and the clone URL
git clone "mero://127.0.0.1:7878/website?link=TOKEN"   # signed out: no MERO_TOKEN, no account
```

A visitor signs every request with its own Ed25519 key (`Authorization: Bearer
vis1.<token>.<key>.<at>.<signature>`, as a node checks it). The node only lets visitors call the
app's `#[app::public]` methods, and never its blob routes, so the app's read views are public and
check the visibility themselves. Packs reach a visitor as download grants valid for an hour
(`packLinks`). In the web UI, opening a shared link (`http://HOST/#/r/REPO?link=TOKEN`) reads the
repository signed out; Settings has the visibility switch and "Create a public link". Pushing,
commenting and filing issues always need a member who may write.

## Tests

```sh
scripts/test-all.sh
```

It builds the devserver, starts two of them (one in verified mode), and runs:

| Suite | What it checks |
| --- | --- |
| `cd app && cargo test` | 27 tests on the real engine. The verifier on real git packs (SHA-1 and SHA-256, tampered, thin, oversized, missing objects). Pushes, compare-and-swap, protection, tags, compaction, writers. Verified pushes: refs move only after the verdict, a stale push is refused, verdicts can't be spoofed, the baseline. Pull requests, approvals, line comments, issues, `fixes #N`. Who reads under each visibility. |
| `scripts/e2e.sh` | Stock git through the helper: clone, push, a lost race, protection, tags, branch delete, compaction, a clone after it, fsck. |
| `scripts/bridge-e2e.sh` | The same over `http://` through `git mero serve` with no helper, plus the bridge's refusals (no credentials, browser origins, non-loopback hosts). |
| `scripts/sha256-e2e.sh` | A SHA-256 repository: push, clone (it stays SHA-256), fsck. |
| `scripts/visibility-e2e.sh` | Private, internal and public: a guest outside the members can't read a private repo and can read an internal one, a signed-out visitor clones and pulls a public one with a link, nobody but a writer pushes, and switching back to private shuts them out again. |
| `scripts/verified-e2e.sh` | Verified pushes: accepted pushes, an incremental push checked against the index, a **forged push** (a commit whose parent was never uploaded) refused with main unmoved, a verified compaction, turning verification on for a repository with history (the baseline). |
| The bridge and SHA-256 suites again, in verified mode | |
| `scripts/compute-check.sh` | The real compute component (`verifyPacks`) on the job node's engine via `meroctl local compute run`: deterministic, incremental with the index, refusals. Runs when `meroctl` is on PATH. |

On real nodes ([docs/cluster.md](docs/cluster.md)): `cluster-e2e.sh` (23 checks, three
accounts each behind its own `meroctl proxy`), `cluster-limits.sh` (the node's 47 MiB blob and
512 KiB argument limits), `cluster-verified.sh` (verified pushes with the compute run on a job
node, about 3 s each) and `cluster-visibility.sh` (an account outside the organization and a
signed-out visitor through a real public link).

## How a push works

1. git runs `git-remote-mero`. `list for-push` reads the app's `refs` view.
2. The helper runs `git pack-objects --revs --max-pack-size=40m` for the new tips, excluding
   every remote tip it has. Packs are self-contained, not thin.
3. It uploads each `.pack` and `.idx` as a blob of the app.
4. **Unverified (the default):** one `push` call carries the packs, the new commits' metadata
   (`git log`) and the ref updates. The app checks every update against the refs as they
   stand (compare-and-swap), protection and fast-forward rules, and applies all of them in one
   log entry, or none. Metadata over 384 KiB goes ahead in `stageCommits` calls (the node's
   argument limit is 512 KiB).
5. **Verified:** each pack is also uploaded as a sealed file, which only the app's compute runs
   can read. `proposePush` checks the compare-and-swap and starts `verifyPacks` on a job node
   with the packs and the repository's object index. The run parses every object, resolves
   deltas, recomputes the ids, checks the pack checksum and checks connectivity: everything a
   new object refers to is in the push or the index. It applies the object-size limit, reads
   the commit metadata from the objects themselves, and writes the new index. The result method
   checks the compare-and-swap again and only then moves the refs. The helper polls `opStatus`.

A fetch reads `packsSince(epoch, position)` and downloads only the packs this clone has not
seen. After a compaction the epoch changes, and the helper starts over unless it already has
everything it was asked for.

## The web UI

| Page | Data |
| --- | --- |
| Home: repositories, new repository | devserver list |
| Code: branch picker, last commit, file tree with the last change per entry, README, languages, about, activity, search box, Download ZIP | views + packs |
| File: syntax colouring, line links, images, rendered Markdown, download, blame, history | packs |
| Blame: who last changed each line (first-parent walk, line diffs carried back) | packs |
| Search: file names and contents at a ref, searched in the browser | packs |
| Commits with a branch graph; commit pages with per-file diffs | `log` view; packs |
| Branches (ahead/behind, protection, compare, delete), tags, compare | views + packs |
| Pull requests: open, conversation, files changed with inline line comments, approve or request changes, required approvals, fast-forward merge, close and reopen | views + calls + packs |
| Issues: list by state and label, new issue, conversation, labels, assignee, close and reopen; closed automatically by `fixes #N` | views + calls |
| Activity (live, from the event stream, with a "verified" badge), insights (commits per week, contributors) | views |
| Settings: default branch, protected branches, writers, required approvals, push verification, storage | views + calls |

A merge from the browser is a fast-forward: the base branch moves to the head's commit with
the same compare-and-swap a push uses. A merge that needs a merge commit or a rebase is done
locally with git and pushed.

## What is simplified, and what is not built

- **Unverified mode trusts writers.** The app cannot read packs, so without verification it
  trusts that a writer's packs hold what its refs need, and that the commit metadata matches.
  Turn verification on (`compute` on a cluster with a job node, `external` on the devserver)
  to remove that trust.
- **The web UI is not wired to a cluster yet.** It talks plain HTTP to the devserver with a
  development account. On a cluster it would ship inside the package as its frontend and use
  mero-js for attestation, passkey sign-in and sealing (`meroctl proxy` refuses browser
  requests on purpose). That swap is confined to `web/js/api.js` and has not been done.
- **The browser downloads every pack** on the first visit, then caches them by content hash.
  The design's per-branch "browse packs" for large repositories are not built.
- **Pull requests and issues live in the same app.** The design puts them in sibling apps.
- **Limits:**
  - A single file whose packed size is over 47 MiB cannot be stored.
  - A push of thousands of refs at once would exceed the node's argument limit.
  - Verified packs go up as sealed files of at most 16 MiB, so they are split at 15 MiB (the
    node's resumable upload sessions are not used).
  - Compaction drops unreachable objects; in unverified mode a force-push racing with it could
    drop an object another push relied on (verified compaction checks this).
- **The devserver is not a cluster.** One process, no replication, no attestation, no
  passkeys; the account comes from `Authorization: Bearer <name>`.
- **Not built:** notifications, shallow or partial clone, CI.

## Calimero version

`app/` and `devserver/` depend on core at rev `b3ba7ef1bc01af095beab22be5e971402bf1c80a`
(1.0.0-rc.37). `calimero-sdk` is not on crates.io. To target the release your cluster runs,
change the `rev` in both `Cargo.toml` files.
