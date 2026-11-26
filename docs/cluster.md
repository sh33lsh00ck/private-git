# Running on a real Calimero cluster

Everything in this prototype was also run against real Calimero nodes (`merod`, release
1.0.0-rc.37), not only the devserver. Two kinds of local cluster cover it:

| Cluster | Script | What runs there |
| --- | --- | --- |
| `meroctl local up --local --nodes 3`: three nodes in one process, three accounts in one organization, one `meroctl proxy` each | `scripts/cluster-up.sh` | `cluster-e2e.sh` (23 checks), `cluster-limits.sh` (the node's size limits) and `cluster-visibility.sh` (private, internal, public) |
| Three `merod run --dev` processes with an operator key, plus a **job node** | `scripts/cluster-compute-up.sh` | `cluster-verified.sh`: verified pushes, with the `verifyPacks` compute run on the job node |

Both are development clusters: mock attestation, development passkeys, unsigned bundles.

## Prerequisites

Build `merod` and `meroctl` from core at the revision the app pins, and put them on PATH:

```sh
git clone https://github.com/calimero-network/core && cd core
git checkout b3ba7ef1bc01af095beab22be5e971402bf1c80a
cargo build -p merod -p meroctl          # a debug build is enough (and quicker)
export PATH=$PWD/target/debug:$PATH
```

## 1. Unverified pushes, three accounts

```sh
APP=$(scripts/cluster-up.sh)        # builds the app, starts the cluster, signs up ada/bob/cy, prints the instance id
scripts/cluster-e2e.sh "$APP"       # ada :7971, bob :7972, cy :7973
APP=$(scripts/cluster-up.sh)        # every run makes one more instance; the limits test wants a fresh one
scripts/cluster-limits.sh "$APP"
```

`cluster-up.sh` signs up ada, bob and cy with development passkeys, each in its own meroctl
home, because sessions are per home and node. Ada creates the organization "Acme" and invites
the other two. Ada then deploys the app, opens it to the organization
(`instance access APP --grant org`), and starts one `meroctl proxy` per account. The proxy
verifies the node's attestation and seals every request. Git reaches the cluster at
`mero://127.0.0.1:797x/<appId>`.

The output of the last run, with this repository's helper and app:

```
  ok  bob pushes main
  ok  cy clones
  ok  the clone matches
  ok  cy pushes
  ok  bob's stale push is refused (compare-and-swap)
  ok  bob rebases and pushes
  ok  the app refuses a push call with a stale old (fetch first), even forced
  ok  two concurrent pushes: one wins, the other is refused
  ok  the loser (bob) is told to fetch first, by git, from the advertised refs
  ok  bob rebases and pushes after losing the race
  ok  ada protects main
  ok  bob (a member) may not unprotect main
  ok  a force-push to protected main is refused
  ok  bob pushes an annotated tag
  ok  bob pushes a branch
  ok  bob deletes the branch
  ok  bob pushes more history
  ok  compaction: 8 packs -> 1
  ok  cy fetches across the compaction
  ok  a fresh clone after compaction has main
  ok  fsck of the fresh clone is clean
  ok  the tag came along
  ok  activity names both pushers
all passed

  ok  a single 50 MiB object is refused with the blob limit
  ok  bob pushes 45 MiB (incompressible) in one push, as several packs
  ok  five more pushes: 7 packs
  ok  compaction over the blob limit: 7 packs -> 3 (compacted 7 packs into 3 (87068 KiB); epoch 1)
  ok  cy clones it after compaction; fsck clean
  ok  bob pushes 3,000 commits with 600-character subjects (over 512 KiB of metadata)
  ok  the app indexed them all (3006 commits)
all passed
```

## 2. Verified pushes on a job node

`meroctl local` cannot take a job node. Its cluster is founded without an operator key, and
registering a job node is an operator decision (`403 no operator key is registered`).
`cluster-compute-up.sh` therefore starts three `merod run --dev` nodes with the node tests'
well-known operator key, then starts a job node and registers it with `ops add-node --role job`.
It packs the app *with its compute component* into a `.mpk`, because a plain `.wasm` upload has
none and gives `"compute": false`. Last, it creates an instance and starts a proxy for the owner.

```sh
URL=$(scripts/cluster-compute-up.sh)      # nodes on 2701-2703, job node 2728, proxy 2781; prints the mero:// URL
scripts/cluster-verified.sh "$URL"
```

```
  ok  verification: a compute run on a job node
  ok  the first push is verified on the job node (2.9 s)
  ok  it ran as compute run 2.3.0
  ok  the verified history clones
  ok  an incremental push verifies against the index (2.9 s)
  ok  a forged push missing its parent is refused by the job node
  ok  main did not move
  ok  a branch is verified
  ok  a delete needs no run
  ok  a verified compaction (3.0 s)
  ok  a fresh clone after it is complete (fsck)
all passed
```

A verified push costs about three seconds on this cluster. Most of that is the leader's
`JOB_POLL` (2 s) noticing the run has finished. The forged push uploads a commit whose parent
was never uploaded. A trusting server would accept it and break every later clone; the job
node refuses it and the ref does not move.

`scripts/compute-check.sh` runs the same compute method with `meroctl local compute run`, with
no cluster at all. It is the quick loop for changing `app/src/verify.rs`.

## 3. Private, internal and public

```sh
APP=$(scripts/cluster-up.sh)
scripts/cluster-visibility.sh "$APP"       # adds dan (outside the organization) with a proxy on :7974
```

```
  ok  bob pushes
  ok  private: dan (outside the organization) cannot clone
  ok  ada opens the instance to any signed-in account
  ok  ada makes the repository internal
  ok  internal: dan clones; fsck clean
  ok  internal: dan cannot push
  ok  ada makes it public
  ok  ada makes a public link (with her passkey)
  ok  a signed-out visitor clones with the link; fsck clean
  ok  the visitor pulls a new push (grants)
  ok  a visitor cannot push
  ok  back to private: the visitor and dan are out
all passed
```

The visitor's `vis1` credential, signed by the helper's pure-Python Ed25519, is accepted by
the node as is. `meroctl proxy` passes a request's own `Authorization` through unchanged, so
any proxy can carry a visitor. Packs download with the grants the app's public `packLinks`
view hands out, because the node keeps visitors off its blob routes.

## The proxy and credentials

- A request **without** an `Authorization` header gets the proxy's own saved session. That
  is what the helper relies on, so run it with no `MERO_TOKEN` and with
  `MERO_NO_CREDENTIAL_HELPER=1`.
- A request **with** one is passed through unchanged. A devserver-style `Bearer bob` gets
  `401`, and another account's real API key acts as that account. Never leave a devserver
  `MERO_TOKEN` set when you use a proxy.
- The proxy logs `METHOD path -> status` only.

## What running on a real node changed

The first cluster run of the unchanged helper and app passed every check the devserver had.
Pushing the node's limits then found these, all now fixed in this repository:

| Found | Fix |
| --- | --- |
| A push of 3,000 commits with long subjects: `413 ARGS_TOO_LARGE` (a call's arguments are at most 512 KiB) | Commit metadata goes ahead in `stageCommits` calls of at most 384 KiB of JSON each; author, email and subject are cut to 200 characters (what the app keeps) |
| A repository over one blob (47 MiB) could not be compacted: compaction made exactly one pack, and over 64 MiB the proxy dropped the connection (`Broken pipe`) | `compact` / `proposeCompact` take several packs; `git mero compact` splits at 40 MiB (15 MiB when verifying) |
| A blob over 47 MiB failed with a broken pipe instead of a reason | The helper refuses it up front with the limit, and checks the id the node answers |
| `mero://host/<alias>`: the node's `/apps/{app}` routes take only ids | A name that is not id-shaped is looked up once as the caller's alias (`GET /auth/aliases/{name}`) |
| A retried push after a lost answer would see its own refs and answer `fetch first` | Calls carry an `idempotencyKey` and are retried on `503` or a lost connection with the same key |
| The compute method's result arrives base64-encoded | The result method decodes it (and still takes plain JSON) |

Still open:
- A single file whose packed size is over 47 MiB cannot be stored, because a pack holds each
  object whole.
- One push of thousands of refs (`--mirror` with many tags) would exceed 512 KiB in the
  final `push` call.
- A sealed file goes up in one request (16 MiB). The node's resumable upload sessions are not
  used, so in verified mode packs are split at 15 MiB.
