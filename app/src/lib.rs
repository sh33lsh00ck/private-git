//! git-repo: one git repository as a Calimero app instance.
//!
//! The app never sees file contents. It holds what a git server needs to decide and order
//! pushes, and what a web UI needs to list history without downloading packs:
//!
//! * **refs**: every branch and tag and the commit (or tag object) it points at;
//! * **packs**: an append-only manifest of packfiles, each a blob of the app together with its
//!   `.idx` blob, in push order; `compact` replaces a prefix with the repacked pack(s) and bumps
//!   the manifest's epoch so clients know to start over;
//! * **commits**: one row per commit (parents, author, time, subject), sent by the pusher. It
//!   is what fast-forward checks and the web UI's history read. In this prototype the app
//!   trusts the pusher for it (design doc, section 11 is the verified version);
//! * **pushes**: a log of who moved which refs, for the activity feed.
//!
//! A push is one log entry and all or nothing: every ref update is checked against the refs as
//! they stand (compare-and-swap), and if any update fails nothing is written.
//!
//! Access: any member of the app's organization may read. Writers are the org's admins and
//! owner, plus the accounts in `writers`, or every member while `writers` is empty. Only
//! admins change settings.

use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};

pub mod verify;

use calimero_sdk::prelude::*;
use calimero_sdk::compute::{self, ComputeOutcome, ComputeStatus};
use calimero_sdk::{files, guards, BlobRef};

/// The most commits one fast-forward or ahead/behind walk visits before it gives up.
const WALK_LIMIT: usize = 20_000;
/// The most rows one view returns.
const PAGE: usize = 1000;

#[app::state(version = 1)]
pub struct GitRepo {
    refs: UnorderedMap<String, String>,
    head: Cell<String>,
    packs: Vector<Pack>,
    epoch: Cell<u32>,
    commits: UnorderedMap<String, Commit>,
    pushes: Vector<PushRecord>,
    protected: Set<String>,
    writers: Set<String>,
    pulls: UnorderedMap<u64, Pull>,
    next_pull: Cell<u64>,
    /// `off`, `compute` (a compute run checks every push) or `external` (a verifier the
    /// platform runs delivers the verdict; the devserver plays it).
    verification: Cell<String>,
    /// Every object id verified so far, sorted: a sealed file of the app.
    index: Cell<BlobRef>,
    ops: UnorderedMap<u64, Op>,
    next_op: Cell<u64>,
    max_object: Cell<u64>,
    issues: UnorderedMap<u64, Issue>,
    next_issue: Cell<u64>,
    required_approvals: Cell<u32>,
    visibility: Cell<String>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Issue {
    title: String,
    body: String,
    author: String,
    state: String,
    labels: Vec<String>,
    assignee: Option<String>,
    created: u64,
    events: Vec<PullEvent>,
}

/// A push or compaction waiting for its verification, or its verdict.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Op {
    kind: String,
    pusher: String,
    packs: Vec<Pack>,
    files: Vec<BlobRef>,
    updates: Vec<PendingUpdate>,
    replaces: Vec<BlobRef>,
    tips: Vec<String>,
    with_index: Option<BlobRef>,
    state: String,
    reason: String,
    refs: Vec<(String, String)>,
    run: Option<String>,
    ts: u64,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct PendingUpdate {
    name: String,
    old: Option<String>,
    new: Option<String>,
    force: bool,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Pull {
    title: String,
    body: String,
    author: String,
    base: String,
    head: String,
    state: String,
    created: u64,
    events: Vec<PullEvent>,
    reviews: BTreeMap<String, String>,
}

/// One entry of a pull request's conversation.
#[derive(Clone, serde::Serialize, serde::Deserialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct PullEvent {
    pub who: String,
    /// `comment`, `approve`, `changes`, `merged`, `closed` or `reopened`.
    pub kind: String,
    pub body: String,
    #[serde(with = "calimero_sdk::json::u64_str")]
    pub ts: u64,
    /// A comment on one line of the diff: the file, and the line in the new version.
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub line: Option<u32>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Pack {
    pack: BlobRef,
    idx: BlobRef,
    size: u64,
    pusher: String,
    ts: u64,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Commit {
    parents: Vec<String>,
    author: String,
    email: String,
    time: u64,
    subject: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct PushRecord {
    pusher: String,
    ts: u64,
    updates: Vec<UpdateRecord>,
    commits: u32,
    #[serde(default)]
    verified: bool,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRecord {
    pub name: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

// ---- inputs ----

/// A packfile and its index, both uploaded as blobs of this app first.
#[derive(serde::Deserialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct PackIn {
    pub pack: BlobRef,
    pub idx: BlobRef,
}

/// One commit the push introduces.
#[derive(serde::Deserialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct CommitIn {
    pub oid: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// Seconds since the epoch (author time).
    #[serde(with = "calimero_sdk::json::u64_str")]
    pub time: u64,
    pub subject: String,
}

/// One ref update: move `name` from `old` to `new`. `old: null` creates the ref, `new: null`
/// deletes it. `force` allows a non-fast-forward update (never on a protected ref).
#[derive(serde::Deserialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct RefUpdate {
    pub name: String,
    pub old: Option<String>,
    pub new: Option<String>,
    pub force: bool,
}

// ---- outputs ----

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct RefStatus {
    pub name: String,
    /// `ok`, or why the update was refused: `fetch first`, `non-fast-forward`, `protected`,
    /// `invalid ref`, `unknown commit`, `already exists`, `too deep`, `atomic push failed`.
    pub status: String,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct PushResult {
    pub ok: bool,
    pub refs: Vec<RefStatus>,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct RefEntry {
    pub name: String,
    pub oid: String,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct RefsView {
    pub head: String,
    pub refs: Vec<RefEntry>,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct PackView {
    pub index: u32,
    pub pack: String,
    pub idx: String,
    #[serde(with = "calimero_sdk::json::u64_str")]
    pub size: u64,
    pub pusher: String,
    #[serde(with = "calimero_sdk::json::u64_str")]
    pub ts: u64,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct PacksView {
    pub epoch: u32,
    /// The position the list starts at: the one asked for, or 0 when the epoch changed.
    pub from: u32,
    pub total: u32,
    pub packs: Vec<PackView>,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct CommitView {
    pub oid: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    #[serde(with = "calimero_sdk::json::u64_str")]
    pub time: u64,
    pub subject: String,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct AheadBehind {
    pub ahead: u32,
    pub behind: u32,
    /// The walk stopped at its limit, so the counts are lower bounds.
    pub truncated: bool,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct PushView {
    pub index: u32,
    pub pusher: String,
    #[serde(with = "calimero_sdk::json::u64_str")]
    pub ts: u64,
    pub updates: Vec<UpdateRecord>,
    pub commits: u32,
    pub verified: bool,
}

/// A pack uploaded twice: as a plain blob (what clients fetch, with its `.idx`) and as a
/// sealed file (what a compute run can read). Both must hold the same bytes.
#[derive(serde::Deserialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedPackIn {
    pub pack: BlobRef,
    pub idx: BlobRef,
    pub file: BlobRef,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct OpView {
    pub id: u32,
    pub kind: String,
    /// `verifying`, `accepted` or `refused`.
    pub state: String,
    pub reason: String,
    pub refs: Vec<RefStatus>,
    pub run: Option<String>,
}

/// What a verifier needs for one waiting operation.
#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct PendingWork {
    pub id: u32,
    pub kind: String,
    pub files: Vec<String>,
    pub index: Option<String>,
    pub tips: Vec<String>,
    #[serde(with = "calimero_sdk::json::u64_str")]
    pub max_object_bytes: u64,
    pub sha256: bool,
}

/// The verdict of a verification run (the compute method's result).
#[derive(Clone, serde::Serialize, serde::Deserialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct Verdict {
    pub op: u32,
    pub ok: bool,
    pub reason: String,
    pub commits: Vec<VerifiedCommit>,
    pub objects: u32,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedCommit {
    pub oid: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    #[serde(with = "calimero_sdk::json::u64_str")]
    pub time: u64,
    pub subject: String,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub head: String,
    pub protected: Vec<String>,
    pub writers: Vec<String>,
    pub epoch: u32,
    pub packs: u32,
    #[serde(with = "calimero_sdk::json::u64_str")]
    pub pack_bytes: u64,
    pub commits: u32,
    pub can_write: bool,
    pub can_admin: bool,
    pub verification: String,
    pub verified_baseline: bool,
    pub required_approvals: u32,
    /// `private` (the organization's members), `internal` (any signed-in account the cluster
    /// lets reach the instance) or `public` (also signed-out visitors through a public link).
    pub visibility: String,
}

/// The packs, each with download grants: how a visitor (who may not use the blob routes)
/// fetches them, with `GET /apps/{app}/blobs/{id}?grant=...` and no credential.
#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct PackLinksView {
    pub epoch: u32,
    pub from: u32,
    pub total: u32,
    pub packs: Vec<PackLink>,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct PackLink {
    pub index: u32,
    pub pack: String,
    pub idx: String,
    pub pack_grant: String,
    pub idx_grant: String,
    #[serde(with = "calimero_sdk::json::u64_str")]
    pub size: u64,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct PullSummary {
    pub number: u32,
    pub title: String,
    pub author: String,
    pub base: String,
    pub head: String,
    pub state: String,
    #[serde(with = "calimero_sdk::json::u64_str")]
    pub created: u64,
    pub approvals: u32,
    pub comments: u32,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct PullView {
    pub number: u32,
    pub title: String,
    pub body: String,
    pub author: String,
    pub base: String,
    pub head: String,
    pub state: String,
    #[serde(with = "calimero_sdk::json::u64_str")]
    pub created: u64,
    pub events: Vec<PullEvent>,
    /// The latest review of each reviewer: `approve` or `changes`.
    pub reviews: BTreeMap<String, String>,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct IssueSummary {
    pub number: u32,
    pub title: String,
    pub author: String,
    pub state: String,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    #[serde(with = "calimero_sdk::json::u64_str")]
    pub created: u64,
    pub comments: u32,
}

#[derive(serde::Serialize, AbiType)]
#[serde(rename_all = "camelCase")]
pub struct IssueView {
    pub number: u32,
    pub title: String,
    pub body: String,
    pub author: String,
    pub state: String,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    #[serde(with = "calimero_sdk::json::u64_str")]
    pub created: u64,
    pub events: Vec<PullEvent>,
}

#[app::error]
pub enum Error {
    /// A blob the push names is not a blob of this app (upload it first).
    UnknownBlob { id: String },
    /// A ref name git would not accept, or not under `refs/heads/` or `refs/tags/`.
    InvalidRef { name: String },
    /// An object id that is not 40 or 64 lowercase hex digits.
    InvalidOid { oid: String },
    /// `compact` named packs that are not the start of the manifest.
    NotAPrefix,
    /// The caller may read but not push.
    NotWriter,
    /// No pull request has this number.
    NoSuchPull { number: u32 },
    /// A pull request needs a title, two different branches, and a head branch that exists.
    BadPull { message: String },
    /// Only the pull request's author or a writer may do this.
    NotAllowed,
    /// This repository verifies pushes: new objects go through `proposePush`.
    VerificationRequired,
    /// A pack's sealed copy does not hold the same bytes as its blob.
    FileMismatch { file: String },
    /// Verification mode is one of `off`, `compute`, `external`.
    BadMode { mode: String },
    /// No verification of this kind is waiting under this id.
    NoSuchOp { id: u32 },
    /// Only the platform delivers an external verdict.
    NotSystem,
    /// Starting the compute run failed.
    ComputeFailed { message: String },
    /// No issue has this number.
    NoSuchIssue { number: u32 },
    /// An issue needs a title; a label is 1 to 50 characters.
    BadIssue { message: String },
}

#[app::event]
pub enum Event {
    /// A push moved refs.
    Pushed { pusher: String, refs: Vec<String>, commits: u32 },
    /// The pack manifest was compacted.
    Compacted { epoch: u32, packs: u32 },
    /// Settings changed.
    SettingsChanged { by: String },
    /// A pull request was opened, commented on, reviewed, merged, closed or reopened.
    PullChanged { number: u32, kind: String, by: String },
    /// An issue was opened, commented on, labelled, assigned, closed or reopened.
    IssueChanged { number: u32, kind: String, by: String },
    /// A verification finished: `accepted` or `refused`.
    Verified { id: u32, state: String, reason: String },
}

fn valid_oid(oid: &str) -> bool {
    (oid.len() == 40 || oid.len() == 64)
        && oid.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The subset of `git check-ref-format` this app needs, under `refs/heads/` or `refs/tags/`.
fn valid_ref(name: &str) -> bool {
    let rest = match name.strip_prefix("refs/heads/").or_else(|| name.strip_prefix("refs/tags/")) {
        Some(r) => r,
        None => return false,
    };
    !rest.is_empty()
        && name.len() <= 255
        && !name.contains("..")
        && !name.contains("@{")
        && !name.ends_with('/')
        && !name.ends_with(".lock")
        && !name.ends_with('.')
        && !rest.split('/').any(|c| c.is_empty() || c.starts_with('.'))
        && !name
            .chars()
            .any(|c| c.is_control() || " ~^:?*[\\".contains(c))
}

/// Who the caller acts for and whether they may write and administer.
fn standing(writers: &Set<String>) -> app::Result<(String, bool, bool)> {
    let account = guards::require_member()?;
    let admin = guards::require_admin().is_ok();
    let writer = admin || writers.is_empty()? || writers.contains(&account)?;
    Ok((account, writer, admin))
}

#[app::logic]
impl GitRepo {
    /// An empty repository whose HEAD is `refs/heads/main`.
    #[app::init]
    pub fn init() -> app::Result<Self> {
        let mut s = Self::load();
        s.head.set(&"refs/heads/main".to_owned())?;
        s.epoch.set(&0)?;
        Ok(s)
    }

    /// Registers commit metadata ahead of a push too large for one call. Writing commit rows
    /// moves no ref, so a push that never follows leaves only unused rows behind.
    pub fn stage_commits(&mut self, commits: Vec<CommitIn>) -> app::Result<u32> {
        let (_, writer, _) = standing(&self.writers)?;
        if !writer {
            app::bail!(Error::NotWriter);
        }
        let mut added = 0;
        for c in commits {
            if !valid_oid(&c.oid) {
                app::bail!(Error::InvalidOid { oid: c.oid });
            }
            if !self.commits.contains(&c.oid)? {
                let _ = self.commits.insert(&c.oid, &to_commit(&c))?;
                added += 1;
            }
        }
        Ok(added)
    }

    /// Applies a push: the packs, the commits they introduce and the ref updates, all or
    /// nothing. Every update must find its ref at `old`. A branch moves only forward unless
    /// `force` is set, and a protected branch never moves backward or disappears. An existing
    /// tag changes only with `force`.
    pub fn push(
        &mut self,
        packs: Vec<PackIn>,
        commits: Vec<CommitIn>,
        updates: Vec<RefUpdate>,
    ) -> app::Result<PushResult> {
        let (pusher, writer, _) = standing(&self.writers)?;
        if !writer {
            app::bail!(Error::NotWriter);
        }
        if self.mode()? != "off" && (!packs.is_empty() || !commits.is_empty()) {
            // Ref-only updates (a delete, a tag or branch at a verified commit) need no check.
            app::bail!(Error::VerificationRequired);
        }
        let mut sizes = Vec::with_capacity(packs.len());
        for p in &packs {
            for blob in [&p.pack, &p.idx] {
                if blob.info().is_none() {
                    app::bail!(Error::UnknownBlob { id: blob.id() });
                }
            }
            sizes.push(p.pack.info().map_or(0, |i| i.size));
        }
        let mut fresh: HashMap<String, Commit> = HashMap::new();
        for c in &commits {
            if !valid_oid(&c.oid) {
                app::bail!(Error::InvalidOid { oid: c.oid.clone() });
            }
            let _ = fresh.insert(c.oid.clone(), to_commit(c));
        }

        let mut statuses = Vec::with_capacity(updates.len());
        for u in &updates {
            let status = self.check_update(u, &fresh)?;
            statuses.push(RefStatus { name: u.name.clone(), status });
        }
        let ok = !updates.is_empty() && statuses.iter().all(|s| s.status == "ok");
        if !ok {
            for s in &mut statuses {
                if s.status == "ok" {
                    s.status = "atomic push failed".to_owned();
                }
            }
            return Ok(PushResult { ok, refs: statuses });
        }

        let packs = packs.into_iter().zip(sizes).map(|(p, size)| (p.pack, p.idx, size)).collect();
        let updates = updates.into_iter().map(|u| PendingUpdate { name: u.name, old: u.old, new: u.new, force: u.force }).collect();
        self.apply_push(pusher, packs, &fresh, updates, false)?;
        Ok(PushResult { ok, refs: statuses })
    }

    /// Replaces the first `replaces.len()` packs of the manifest with the repacked `packs`
    /// (one, or several when the repository is over one blob's 47 MiB) and starts a new
    /// epoch. The caller is trusted to have repacked every object the replaced packs held;
    /// with verification on, `proposeCompact` checks it instead.
    pub fn compact(&mut self, replaces: Vec<BlobRef>, packs: Vec<PackIn>) -> app::Result<u32> {
        let (pusher, writer, _) = standing(&self.writers)?;
        if !writer {
            app::bail!(Error::NotWriter);
        }
        if self.mode()? != "off" {
            app::bail!(Error::VerificationRequired);
        }
        if packs.is_empty() {
            app::bail!(Error::NotAPrefix);
        }
        for blob in packs.iter().flat_map(|p| [&p.pack, &p.idx]) {
            if blob.info().is_none() {
                app::bail!(Error::UnknownBlob { id: blob.id() });
            }
        }
        if !self.is_prefix(&replaces)? {
            app::bail!(Error::NotAPrefix);
        }
        let ts = env::time_now();
        let new = packs
            .iter()
            .map(|p| Pack { pack: p.pack, idx: p.idx, size: p.pack.info().map_or(0, |i| i.size), pusher: pusher.clone(), ts })
            .collect();
        self.apply_compact(&replaces, new)
    }

    /// Admins: the branch HEAD points at.
    pub fn set_head(&mut self, name: String) -> app::Result<()> {
        let by = guards::require_admin()?;
        if !valid_ref(&name) || !name.starts_with("refs/heads/") {
            app::bail!(Error::InvalidRef { name });
        }
        self.head.set(&name)?;
        env::emit(Event::SettingsChanged { by }, Audience::All)?;
        Ok(())
    }

    /// Admins: protects a branch (no force-push, no delete) or lifts the protection.
    pub fn set_protected(&mut self, name: String, protected: bool) -> app::Result<()> {
        let by = guards::require_admin()?;
        if !valid_ref(&name) {
            app::bail!(Error::InvalidRef { name });
        }
        let _ = if protected { self.protected.insert(&name)? } else { self.protected.remove(&name)? };
        env::emit(Event::SettingsChanged { by }, Audience::All)?;
        Ok(())
    }

    /// Admins: who may read the repository: `private` (the organization's members),
    /// `internal` (any signed-in account; the instance must also admit them, e.g.
    /// `meroctl instance access APP --grant org --grant anyone`) or `public` (also signed-out
    /// visitors through one of the instance's public links). Writing always needs a writer.
    pub fn set_visibility(&mut self, visibility: String) -> app::Result<()> {
        let by = guards::require_admin()?;
        if !["private", "internal", "public"].contains(&visibility.as_str()) {
            app::bail!(Error::BadMode { mode: visibility });
        }
        self.visibility.set(&visibility)?;
        env::emit(Event::SettingsChanged { by }, Audience::All)?;
        Ok(())
    }

    /// The packs after a position with download grants valid for an hour, for readers who
    /// cannot use the blob routes (visitors). Same paging as `packsSince`.
    #[app::view]
    #[app::public]
    pub fn pack_links(&self, epoch: u32, from: u32) -> app::Result<PackLinksView> {
        self.require_reader()?;
        let page = self.packs_since_inner(epoch, from)?;
        let packs = page
            .packs
            .into_iter()
            .map(|p| PackLink {
                pack_grant: BlobRef::parse(&p.pack).map(|b| b.grant(3600)).unwrap_or_default(),
                idx_grant: BlobRef::parse(&p.idx).map(|b| b.grant(3600)).unwrap_or_default(),
                index: p.index,
                pack: p.pack,
                idx: p.idx,
                size: p.size,
            })
            .collect();
        Ok(PackLinksView { epoch: page.epoch, from: page.from, total: page.total, packs })
    }

    /// Admins: how many approvals a pull request needs before it can be merged (0: none).
    /// An outstanding "changes requested" review also blocks the merge.
    pub fn set_required_approvals(&mut self, count: u32) -> app::Result<()> {
        let by = guards::require_admin()?;
        self.required_approvals.set(&count.min(10))?;
        env::emit(Event::SettingsChanged { by }, Audience::All)?;
        Ok(())
    }

    /// Admins: the accounts that may push besides admins. Empty: every member may push.
    pub fn set_writers(&mut self, accounts: Vec<String>) -> app::Result<()> {
        let by = guards::require_admin()?;
        let _ = self.writers.clear()?;
        for a in &accounts {
            let _ = self.writers.insert(a)?;
        }
        env::emit(Event::SettingsChanged { by }, Audience::All)?;
        Ok(())
    }

    // ---- verified pushes (design doc, section 11) ----

    /// Admins: turns push verification `off`, or on with `compute` (a compute run on a job
    /// node checks each push) or `external` (the platform's verifier delivers the verdict;
    /// the devserver uses this). `maxObjectBytes` caps any one file.
    pub fn set_verification(&mut self, mode: String, max_object_bytes: Option<u64>) -> app::Result<()> {
        let by = guards::require_admin()?;
        if !["off", "compute", "external"].contains(&mode.as_str()) {
            app::bail!(Error::BadMode { mode });
        }
        self.verification.set(&mode)?;
        if let Some(n) = max_object_bytes {
            self.max_object.set(&n)?;
        }
        env::emit(Event::SettingsChanged { by }, Audience::All)?;
        Ok(())
    }

    /// Writers: proposes a push whose packs a verifier checks before any ref moves. The
    /// compare-and-swap is checked now (a stale view fails at once) and again with the
    /// verdict. Answers the operation; follow it with `opStatus`.
    pub fn propose_push(&mut self, packs: Vec<VerifiedPackIn>, updates: Vec<RefUpdate>) -> app::Result<OpView> {
        let (pusher, writer, _) = standing(&self.writers)?;
        if !writer {
            app::bail!(Error::NotWriter);
        }
        let stored = self.check_verified_packs(&packs)?;
        if self.index.get()?.is_none() && !self.packs.is_empty()? {
            return self.refuse_now("push", "this repository has unverified packs: run `git mero compact` once to verify a baseline");
        }
        // Early compare-and-swap, with the new commits unknown yet: only stale views fail here.
        let mut statuses = Vec::new();
        for u in &updates {
            let current = self.refs.get(&u.name)?;
            let status = if !valid_ref(&u.name) { "invalid ref" } else if current != u.old { "fetch first" } else { "ok" };
            statuses.push((u.name.clone(), status.to_owned()));
        }
        if updates.is_empty() || statuses.iter().any(|(_, st)| st != "ok") {
            let id = self.store_op(Op {
                kind: "push".into(), pusher, packs: Vec::new(), files: Vec::new(), updates: Vec::new(), replaces: Vec::new(),
                tips: Vec::new(), with_index: None, state: "refused".into(), reason: "a ref moved".into(),
                refs: fail_others(statuses), run: None, ts: env::time_now(),
            })?;
            return self.op_status(id);
        }
        let tips = updates.iter().filter_map(|u| u.new.clone()).collect();
        let files = packs.iter().map(|p| p.file).collect();
        let updates = updates.into_iter().map(|u| PendingUpdate { name: u.name, old: u.old, new: u.new, force: u.force }).collect();
        let index = self.index.get()?;
        let id = self.store_op(Op {
            kind: "push".into(), pusher, packs: stored, files, updates, replaces: Vec::new(), tips, with_index: index,
            state: "verifying".into(), reason: String::new(), refs: Vec::new(), run: None, ts: env::time_now(),
        })?;
        self.start_verification(id)?;
        self.op_status(id)
    }

    /// Writers: proposes replacing the first packs of the manifest with one repacked pack,
    /// verified to hold everything every ref needs (no index: the pack must be complete).
    /// The first compaction of a repository gives verification its baseline.
    pub fn propose_compact(&mut self, replaces: Vec<BlobRef>, packs: Vec<VerifiedPackIn>) -> app::Result<OpView> {
        let (pusher, writer, _) = standing(&self.writers)?;
        if !writer {
            app::bail!(Error::NotWriter);
        }
        if packs.is_empty() {
            app::bail!(Error::NotAPrefix);
        }
        let stored = self.check_verified_packs(&packs)?;
        if !self.is_prefix(&replaces)? {
            app::bail!(Error::NotAPrefix);
        }
        let mut tips = Vec::new();
        for entry in self.refs.iter() {
            tips.push(entry?.1);
        }
        let id = self.store_op(Op {
            kind: "compact".into(), pusher, packs: stored, files: packs.iter().map(|p| p.file).collect(), updates: Vec::new(), replaces, tips,
            with_index: None, state: "verifying".into(), reason: String::new(), refs: Vec::new(), run: None, ts: env::time_now(),
        })?;
        self.start_verification(id)?;
        self.op_status(id)
    }

    /// The verdict of a verification compute run (`verifyPacks`).
    #[app::compute_result]
    pub fn on_verified(&mut self, outcome: ComputeOutcome) -> app::Result<()> {
        let run = outcome.run.to_string();
        let mut found = None;
        for entry in self.ops.iter() {
            let (id, op) = entry?;
            if op.run.as_deref() == Some(run.as_str()) && op.state == "verifying" {
                found = Some(id);
            }
        }
        let Some(id) = found else { return Ok(()) };
        let id = u32::try_from(id).unwrap_or(u32::MAX);
        let verdict = match (outcome.status, outcome.result.as_deref()) {
            (ComputeStatus::Done, Some(r)) => decode_verdict(r).unwrap_or_else(|e| Verdict {
                op: id, ok: false, reason: format!("unreadable verdict: {e}"), commits: Vec::new(), objects: 0,
            }),
            (status, _) => Verdict {
                op: id, ok: false, reason: format!("verification run {status:?}: {}", outcome.reason.clone().unwrap_or_default()),
                commits: Vec::new(), objects: 0,
            },
        };
        let index = outcome.outputs.first().map(|o| o.id);
        self.finish_op(id, verdict, index)
    }

    /// The platform's external verifier (mode `external`) delivers a verdict. Only the
    /// system may call it; on a node no client can.
    #[app::allow(system)]
    pub fn deliver_verdict(&mut self, verdict: Verdict, index: Option<BlobRef>) -> app::Result<()> {
        if env::caller() != Caller::System {
            app::bail!(Error::NotSystem);
        }
        if self.mode()? != "external" {
            app::bail!(Error::BadMode { mode: self.mode()? });
        }
        self.finish_op(verdict.op, verdict.clone(), index)
    }

    /// Checks packs against everything a repository already holds, on a job node: the
    /// pack files are this run's inputs, followed by the index when `withIndex`. Writes the
    /// new index as the run's one output.
    #[app::compute(fuel = 1_000_000_000_000, memory_mib = 2048, wall_secs = 600, result = "on_verified")]
    pub fn verify_packs(op: u32, tips: Vec<String>, max_object_bytes: u64, with_index: bool, sha256: bool) -> app::Result<Verdict> {
        use std::io::{Read as _, Write as _};
        let mut inputs = compute::inputs();
        let index_ref = if with_index { inputs.pop() } else { None };
        let mut packs = Vec::with_capacity(inputs.len());
        for (i, f) in inputs.iter().enumerate() {
            let mut buf = Vec::new();
            let _ = files::open(f)?.read_to_end(&mut buf)?;
            packs.push(buf);
            compute::progress(u8::try_from(10 + 40 * (i + 1) / inputs.len().max(1)).unwrap_or(50), "read packs");
        }
        let mut index = Vec::new();
        if let Some(r) = index_ref {
            let _ = files::open(&r)?.read_to_end(&mut index)?;
        }
        let format = if sha256 { verify::Format::Sha256 } else { verify::Format::Sha1 };
        match verify::verify(&packs, &index, &tips, max_object_bytes, format) {
            Ok(v) => {
                let mut w = files::create()?;
                w.write_all(&v.new_index)?;
                let _ = w.finish()?;
                Ok(Verdict { op, ok: true, reason: String::new(), commits: v.commits.into_iter().map(Into::into).collect(), objects: u32::try_from(v.objects).unwrap_or(u32::MAX) })
            }
            Err(reason) => Ok(Verdict { op, ok: false, reason, commits: Vec::new(), objects: 0 }),
        }
    }

    /// One verification's state: `verifying`, `accepted` or `refused` (with why).
    #[app::view]
    pub fn op_status(&self, id: u32) -> app::Result<OpView> {
        let _ = guards::require_member()?;
        let Some(op) = self.ops.get(&u64::from(id))? else { app::bail!(Error::NoSuchOp { id }) };
        Ok(OpView {
            id,
            kind: op.kind,
            state: op.state,
            reason: op.reason,
            refs: op.refs.into_iter().map(|(name, status)| RefStatus { name, status }).collect(),
            run: op.run,
        })
    }

    /// What the external verifier has to check: every operation still verifying.
    #[app::view]
    pub fn pending_work(&self) -> app::Result<Vec<PendingWork>> {
        let _ = guards::require_member()?;
        let max = self.max_object_bytes()?;
        let mut out = Vec::new();
        for entry in self.ops.iter() {
            let (id, op) = entry?;
            if op.state != "verifying" {
                continue;
            }
            out.push(PendingWork {
                id: u32::try_from(id).unwrap_or(u32::MAX),
                kind: op.kind,
                files: op.files.iter().map(BlobRef::id).collect(),
                index: op.with_index.map(|b| b.id()),
                sha256: op.tips.first().is_some_and(|t| t.len() == 64),
                tips: op.tips,
                max_object_bytes: max,
            });
        }
        Ok(out)
    }

    // ---- issues ----

    /// Any member: opens an issue. Returns its number.
    pub fn open_issue(&mut self, title: String, body: String, labels: Vec<String>) -> app::Result<u32> {
        let author = guards::require_member()?;
        if title.trim().is_empty() {
            app::bail!(Error::BadIssue { message: "an issue needs a title".to_owned() });
        }
        let labels = clean_labels(labels)?;
        let number = self.next_issue.get()?.unwrap_or(0) + 1;
        self.next_issue.set(&number)?;
        let _ = self.issues.insert(&number, &Issue {
            title: title.chars().take(200).collect(),
            body: body.chars().take(20_000).collect(),
            author: author.clone(),
            state: "open".into(),
            labels,
            assignee: None,
            created: env::time_now(),
            events: Vec::new(),
        })?;
        let number = u32::try_from(number).unwrap_or(u32::MAX);
        env::emit(Event::IssueChanged { number, kind: "opened".into(), by: author }, Audience::All)?;
        Ok(number)
    }

    /// Any member: comments on an issue.
    pub fn comment_issue(&mut self, number: u32, body: String) -> app::Result<()> {
        let who = guards::require_member()?;
        if body.trim().is_empty() {
            app::bail!(Error::BadIssue { message: "empty comment".to_owned() });
        }
        self.issue_event(number, &who, "comment", body.chars().take(20_000).collect(), |_| Ok(()))
    }

    /// The author or a writer: closes (`closed`) or reopens (`open`) an issue.
    pub fn set_issue_state(&mut self, number: u32, state: String) -> app::Result<()> {
        let (who, writer, _) = standing(&self.writers)?;
        let issue = self.issue_row(number)?;
        if !writer && who != issue.author {
            app::bail!(Error::NotAllowed);
        }
        let kind = match (issue.state.as_str(), state.as_str()) {
            ("open", "closed") => "closed",
            ("closed", "open") => "reopened",
            _ => app::bail!(Error::BadIssue { message: format!("cannot go from {} to {state}", issue.state) }),
        };
        self.issue_event(number, &who, kind, String::new(), |i| {
            i.state = state;
            Ok(())
        })
    }

    /// The author or a writer: replaces an issue's labels.
    pub fn set_issue_labels(&mut self, number: u32, labels: Vec<String>) -> app::Result<()> {
        let (who, writer, _) = standing(&self.writers)?;
        if !writer && who != self.issue_row(number)?.author {
            app::bail!(Error::NotAllowed);
        }
        let labels = clean_labels(labels)?;
        let body = labels.join(", ");
        self.issue_event(number, &who, "labeled", body, |i| {
            i.labels = labels;
            Ok(())
        })
    }

    /// Writers: assigns an issue to an account, or unassigns it (`null`).
    pub fn assign_issue(&mut self, number: u32, assignee: Option<String>) -> app::Result<()> {
        let (who, writer, _) = standing(&self.writers)?;
        if !writer {
            app::bail!(Error::NotWriter);
        }
        let body = assignee.clone().unwrap_or_default();
        self.issue_event(number, &who, "assigned", body, |i| {
            i.assignee = assignee;
            Ok(())
        })
    }

    /// Issues in `state` (`open`, `closed`), newest first, optionally with a label.
    #[app::view]
    #[app::public]
    pub fn issues(&self, state: String, label: Option<String>) -> app::Result<Vec<IssueSummary>> {
        self.require_reader()?;
        let mut out = Vec::new();
        for entry in self.issues.iter() {
            let (number, i) = entry?;
            if i.state != state || label.as_ref().is_some_and(|l| !i.labels.contains(l)) {
                continue;
            }
            out.push(IssueSummary {
                number: u32::try_from(number).unwrap_or(u32::MAX),
                comments: u32::try_from(i.events.iter().filter(|e| e.kind == "comment").count()).unwrap_or(0),
                title: i.title,
                author: i.author,
                state: i.state,
                labels: i.labels,
                assignee: i.assignee,
                created: i.created,
            });
        }
        out.reverse();
        out.truncate(PAGE);
        Ok(out)
    }

    /// One issue with its conversation, or `null`.
    #[app::view]
    #[app::public]
    pub fn issue(&self, number: u32) -> app::Result<Option<IssueView>> {
        self.require_reader()?;
        Ok(self.issues.get(&u64::from(number))?.map(|i| IssueView {
            number,
            title: i.title,
            body: i.body,
            author: i.author,
            state: i.state,
            labels: i.labels,
            assignee: i.assignee,
            created: i.created,
            events: i.events,
        }))
    }

    // ---- pull requests ----
    //
    // In the design these live in a sibling app; the prototype keeps them here. A merge from
    // the browser is a fast-forward: the base branch moves to the head's commit by the same
    // compare-and-swap a push uses, so no objects need to be made.

    /// Any member: opens a pull request to merge branch `head` into `base`. Returns its number.
    pub fn open_pull(&mut self, title: String, body: String, base: String, head: String) -> app::Result<u32> {
        let author = guards::require_member()?;
        let bad = |m: &str| Error::BadPull { message: m.to_owned() };
        if title.trim().is_empty() {
            app::bail!(bad("a pull request needs a title"));
        }
        if !valid_ref(&base) || !valid_ref(&head) || !base.starts_with("refs/heads/") || !head.starts_with("refs/heads/") {
            app::bail!(bad("base and head must be branches"));
        }
        if base == head {
            app::bail!(bad("base and head are the same branch"));
        }
        if !self.refs.contains(&head)? || !self.refs.contains(&base)? {
            app::bail!(bad("both branches must exist"));
        }
        let number = self.next_pull.get()?.unwrap_or(0) + 1;
        self.next_pull.set(&number)?;
        let _ = self.pulls.insert(&number, &Pull {
            title: title.chars().take(200).collect(),
            body: body.chars().take(20_000).collect(),
            author: author.clone(),
            base,
            head,
            state: "open".to_owned(),
            created: env::time_now(),
            events: Vec::new(),
            reviews: BTreeMap::new(),
        })?;
        let number = u32::try_from(number).unwrap_or(u32::MAX);
        env::emit(Event::PullChanged { number, kind: "opened".to_owned(), by: author }, Audience::All)?;
        Ok(number)
    }

    /// Any member: comments on a pull request; `kind` `approve` or `changes` also records a
    /// review (not on one's own pull request).
    pub fn comment_pull(&mut self, number: u32, kind: String, body: String, path: Option<String>, line: Option<u32>) -> app::Result<()> {
        let who = guards::require_member()?;
        let mut pull = self.pull_row(number)?;
        match kind.as_str() {
            "comment" if body.trim().is_empty() => app::bail!(Error::BadPull { message: "empty comment".to_owned() }),
            "comment" => {}
            "approve" | "changes" if who == pull.author => app::bail!(Error::NotAllowed),
            "approve" | "changes" => {
                let _ = pull.reviews.insert(who.clone(), kind.clone());
            }
            _ => app::bail!(Error::BadPull { message: format!("unknown kind {kind}") }),
        }
        let path = path.filter(|_| kind == "comment").map(|p| p.chars().take(500).collect::<String>());
        pull.events.push(PullEvent { who: who.clone(), kind: kind.clone(), body: body.chars().take(20_000).collect(), ts: env::time_now(), line: line.filter(|_| path.is_some()), path });
        let _ = self.pulls.insert(&u64::from(number), &pull)?;
        env::emit(Event::PullChanged { number, kind, by: who }, Audience::All)?;
        Ok(())
    }

    /// Writers: merges a pull request by fast-forwarding its base to its head, if both are
    /// still where the caller saw them. Answers `merged`, or why not: `not open`, `needs N
    /// approvals`, `changes requested`,
    /// `branch moved` (fetch again), `not a fast-forward`.
    pub fn merge_pull(&mut self, number: u32, expected_base: String, expected_head: String) -> app::Result<String> {
        let (who, writer, _) = standing(&self.writers)?;
        if !writer {
            app::bail!(Error::NotWriter);
        }
        let mut pull = self.pull_row(number)?;
        if pull.state != "open" {
            return Ok("not open".to_owned());
        }
        let needed = self.required_approvals.get()?.unwrap_or(0) as usize;
        let approvals = pull.reviews.values().filter(|v| *v == "approve").count();
        if pull.reviews.values().any(|v| v == "changes") {
            return Ok("changes requested".to_owned());
        }
        if approvals < needed {
            return Ok(format!("needs {needed} approval{}", if needed == 1 { "" } else { "s" }));
        }
        if self.refs.get(&pull.base)?.as_deref() != Some(expected_base.as_str())
            || self.refs.get(&pull.head)?.as_deref() != Some(expected_head.as_str())
        {
            return Ok("branch moved".to_owned());
        }
        if self.descends(&expected_head, &expected_base, &HashMap::new())? != Some(true) {
            return Ok("not a fast-forward".to_owned());
        }
        let _ = self.refs.insert(&pull.base, &expected_head)?;
        let ts = env::time_now();
        let added = 0;
        let _ = self.pushes.push(&PushRecord {
            pusher: who.clone(),
            ts,
            updates: vec![UpdateRecord { name: pull.base.clone(), old: Some(expected_base), new: Some(expected_head) }],
            commits: added,
            verified: false,
        })?;
        pull.state = "merged".to_owned();
        pull.events.push(PullEvent { who: who.clone(), kind: "merged".to_owned(), body: String::new(), ts, path: None, line: None });
        let _ = self.pulls.insert(&u64::from(number), &pull)?;
        env::emit(Event::Pushed { pusher: who.clone(), refs: vec![pull.base], commits: added }, Audience::All)?;
        env::emit(Event::PullChanged { number, kind: "merged".to_owned(), by: who }, Audience::All)?;
        Ok("merged".to_owned())
    }

    /// The author or a writer: closes (`closed`) or reopens (`open`) a pull request.
    pub fn set_pull_state(&mut self, number: u32, state: String) -> app::Result<()> {
        let (who, writer, _) = standing(&self.writers)?;
        let mut pull = self.pull_row(number)?;
        if !writer && who != pull.author {
            app::bail!(Error::NotAllowed);
        }
        let kind = match (pull.state.as_str(), state.as_str()) {
            ("open", "closed") => "closed",
            ("closed", "open") => "reopened",
            _ => app::bail!(Error::BadPull { message: format!("cannot go from {} to {state}", pull.state) }),
        };
        pull.state = state;
        pull.events.push(PullEvent { who: who.clone(), kind: kind.to_owned(), body: String::new(), ts: env::time_now(), path: None, line: None });
        let _ = self.pulls.insert(&u64::from(number), &pull)?;
        env::emit(Event::PullChanged { number, kind: kind.to_owned(), by: who }, Audience::All)?;
        Ok(())
    }

    /// Pull requests in `state` (`open`, `merged`, `closed`), newest first.
    #[app::view]
    #[app::public]
    pub fn pulls(&self, state: String) -> app::Result<Vec<PullSummary>> {
        self.require_reader()?;
        let mut out = Vec::new();
        for entry in self.pulls.iter() {
            let (number, p) = entry?;
            if p.state != state {
                continue;
            }
            out.push(PullSummary {
                number: u32::try_from(number).unwrap_or(u32::MAX),
                approvals: u32::try_from(p.reviews.values().filter(|v| *v == "approve").count()).unwrap_or(0),
                comments: u32::try_from(p.events.iter().filter(|e| e.kind == "comment").count()).unwrap_or(0),
                title: p.title,
                author: p.author,
                base: p.base,
                head: p.head,
                state: p.state,
                created: p.created,
            });
        }
        out.reverse();
        out.truncate(PAGE);
        Ok(out)
    }

    /// One pull request with its conversation, or `null`.
    #[app::view]
    #[app::public]
    pub fn pull(&self, number: u32) -> app::Result<Option<PullView>> {
        self.require_reader()?;
        Ok(self.pulls.get(&u64::from(number))?.map(|p| PullView {
            number,
            title: p.title,
            body: p.body,
            author: p.author,
            base: p.base,
            head: p.head,
            state: p.state,
            created: p.created,
            events: p.events,
            reviews: p.reviews,
        }))
    }

    // ---- views ----

    /// Every ref and HEAD, as git's ref advertisement needs them.
    #[app::view]
    #[app::public]
    pub fn refs(&self) -> app::Result<RefsView> {
        self.require_reader()?;
        let mut refs = Vec::new();
        for entry in self.refs.iter() {
            let (name, oid) = entry?;
            refs.push(RefEntry { name, oid });
        }
        Ok(RefsView { head: self.head()?, refs })
    }

    /// The packs from position `from` on, if the manifest is still in `epoch`; else every
    /// pack (`from` 0), because a compaction replaced what the client had.
    #[app::view]
    #[app::public]
    pub fn packs_since(&self, epoch: u32, from: u32) -> app::Result<PacksView> {
        self.require_reader()?;
        self.packs_since_inner(epoch, from)
    }

    /// History from `start` (a ref name or a commit id), newest first by author time, as
    /// `git log` orders it: `skip` commits, then at most `limit` (1000 at most).
    #[app::view]
    #[app::public]
    pub fn log(&self, start: String, skip: u32, limit: u32) -> app::Result<Vec<CommitView>> {
        self.require_reader()?;
        let Some(tip) = self.resolve(&start)? else { return Ok(Vec::new()) };
        let limit = (limit as usize).min(PAGE);
        let mut heap: BinaryHeap<(u64, String)> = BinaryHeap::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut out = Vec::new();
        let mut skipped = 0;
        if let Some(c) = self.commits.get(&tip)? {
            heap.push((c.time, tip.clone()));
            let _ = seen.insert(tip);
        }
        while let Some((_, oid)) = heap.pop() {
            let Some(c) = self.commits.get(&oid)? else { continue };
            for p in &c.parents {
                if seen.insert(p.clone()) {
                    if let Some(pc) = self.commits.get(p)? {
                        heap.push((pc.time, p.clone()));
                    }
                }
            }
            if skipped < skip {
                skipped += 1;
                continue;
            }
            out.push(view_of(oid, c));
            if out.len() >= limit || seen.len() > WALK_LIMIT {
                break;
            }
        }
        Ok(out)
    }

    /// One commit's metadata, or `null` if the app holds no row for it.
    #[app::view]
    #[app::public]
    pub fn commit(&self, oid: String) -> app::Result<Option<CommitView>> {
        self.require_reader()?;
        Ok(self.commits.get(&oid)?.map(|c| view_of(oid, c)))
    }

    /// How many commits `head` has that `base` lacks (ahead), and the reverse (behind).
    #[app::view]
    #[app::public]
    pub fn ahead_behind(&self, base: String, head: String) -> app::Result<AheadBehind> {
        self.require_reader()?;
        let (Some(b), Some(h)) = (self.resolve(&base)?, self.resolve(&head)?) else {
            return Ok(AheadBehind { ahead: 0, behind: 0, truncated: false });
        };
        let (from_base, t1) = self.reachable(&b, &HashMap::new())?;
        let (from_head, t2) = self.reachable(&h, &HashMap::new())?;
        let ahead = from_head.difference(&from_base).count();
        let behind = from_base.difference(&from_head).count();
        Ok(AheadBehind {
            ahead: u32::try_from(ahead).unwrap_or(u32::MAX),
            behind: u32::try_from(behind).unwrap_or(u32::MAX),
            truncated: t1 || t2,
        })
    }

    /// The latest pushes, newest first.
    #[app::view]
    #[app::public]
    pub fn activity(&self, limit: u32) -> app::Result<Vec<PushView>> {
        self.require_reader()?;
        let len = self.pushes.len()?;
        let limit = u64::from(limit.min(PAGE as u32));
        let mut out = Vec::new();
        let mut i = len;
        while i > 0 && (out.len() as u64) < limit {
            i -= 1;
            if let Some(p) = self.pushes.get(i)? {
                out.push(PushView {
                    index: u32::try_from(i).unwrap_or(u32::MAX),
                    pusher: p.pusher,
                    ts: p.ts,
                    updates: p.updates,
                    commits: p.commits,
                    verified: p.verified,
                });
            }
        }
        Ok(out)
    }

    /// Settings, sizes, and what the caller may do.
    #[app::view]
    #[app::public]
    pub fn settings(&self) -> app::Result<Settings> {
        self.require_reader()?;
        let (can_write, can_admin) = standing(&self.writers).map_or((false, false), |(_, w, a)| (w, a));
        let protected = self.protected.iter().collect::<Result<Vec<_>, _>>()?;
        let writers = self.writers.iter().collect::<Result<Vec<_>, _>>()?;
        let mut pack_bytes = 0;
        let mut packs = 0u32;
        for p in self.packs.iter() {
            pack_bytes += p?.size;
            packs += 1;
        }
        Ok(Settings {
            head: self.head()?,
            protected,
            writers,
            epoch: self.epoch.get()?.unwrap_or(0),
            packs,
            pack_bytes,
            commits: u32::try_from(self.commits.len()?).unwrap_or(u32::MAX),
            can_write,
            can_admin,
            verification: self.mode()?,
            verified_baseline: self.index.get()?.is_some(),
            required_approvals: self.required_approvals.get()?.unwrap_or(0),
            visibility: self.visibility()?,
        })
    }
}

impl GitRepo {
    fn packs_since_inner(&self, epoch: u32, from: u32) -> app::Result<PacksView> {
        let current = self.epoch.get()?.unwrap_or(0);
        let from = if epoch == current { from } else { 0 };
        let total = u32::try_from(self.packs.len()?).unwrap_or(u32::MAX);
        let mut packs = Vec::new();
        for (i, p) in self.packs.iter().enumerate().skip(from as usize).take(PAGE) {
            let p = p?;
            packs.push(PackView {
                index: u32::try_from(i).unwrap_or(u32::MAX),
                pack: p.pack.id(),
                idx: p.idx.id(),
                size: p.size,
                pusher: p.pusher,
                ts: p.ts,
            });
        }
        Ok(PacksView { epoch: current, from, total, packs })
    }

    fn visibility(&self) -> app::Result<String> {
        Ok(self.visibility.get()?.unwrap_or_else(|| "private".to_owned()))
    }

    /// Who may read: the organization's members always; any signed-in account when the
    /// repository is internal or public; a visitor through a public link only when public.
    fn require_reader(&self) -> app::Result<()> {
        let visibility = self.visibility()?;
        match env::caller() {
            Caller::Account(_) | Caller::ApiKey { .. } if visibility != "private" => Ok(()),
            Caller::Account(_) | Caller::ApiKey { .. } => guards::require_member().map(drop),
            Caller::Visitor { .. } if visibility == "public" => Ok(()),
            _ => Err(AppError::forbidden()),
        }
    }

    fn mode(&self) -> app::Result<String> {
        Ok(self.verification.get()?.unwrap_or_else(|| "off".to_owned()))
    }

    fn max_object_bytes(&self) -> app::Result<u64> {
        Ok(self.max_object.get()?.unwrap_or(45 * 1024 * 1024))
    }

    fn is_prefix(&self, replaces: &[BlobRef]) -> app::Result<bool> {
        let len = self.packs.len()?;
        if replaces.is_empty() || replaces.len() as u64 > len {
            return Ok(false);
        }
        for (i, r) in replaces.iter().enumerate() {
            if self.packs.get(i as u64)?.map(|p| p.pack) != Some(*r) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn check_verified_packs(&self, packs: &[VerifiedPackIn]) -> app::Result<Vec<Pack>> {
        let mut stored = Vec::new();
        for p in packs {
            for blob in [&p.pack, &p.idx, &p.file] {
                if blob.info().is_none() {
                    app::bail!(Error::UnknownBlob { id: blob.id() });
                }
            }
            let (blob, file) = (p.pack.info(), p.file.info());
            // A blob's id is the SHA-256 of its bytes; a file's info gives its plaintext's.
            let same = matches!((&blob, &file), (Some(b), Some(f)) if b.size == f.size && f.sha256.as_slice() == p.pack.sha256().as_slice());
            if !same {
                app::bail!(Error::FileMismatch { file: p.file.id() });
            }
            stored.push(Pack { pack: p.pack, idx: p.idx, size: blob.map_or(0, |b| b.size), pusher: String::new(), ts: 0 });
        }
        Ok(stored)
    }

    fn store_op(&mut self, op: Op) -> app::Result<u32> {
        let id = self.next_op.get()?.unwrap_or(0) + 1;
        self.next_op.set(&id)?;
        let _ = self.ops.insert(&id, &op)?;
        Ok(u32::try_from(id).unwrap_or(u32::MAX))
    }

    fn refuse_now(&mut self, kind: &str, reason: &str) -> app::Result<OpView> {
        let id = self.store_op(Op {
            kind: kind.into(), pusher: String::new(), packs: Vec::new(), files: Vec::new(), updates: Vec::new(),
            replaces: Vec::new(), tips: Vec::new(), with_index: None, state: "refused".into(), reason: reason.into(),
            refs: Vec::new(), run: None, ts: env::time_now(),
        })?;
        self.op_status(id)
    }

    /// Starts the compute run (mode `compute`); in mode `external` the verifier finds the
    /// work through `pendingWork`.
    fn start_verification(&mut self, id: u32) -> app::Result<()> {
        if self.mode()? != "compute" {
            return Ok(());
        }
        let Some(mut op) = self.ops.get(&u64::from(id))? else { return Ok(()) };
        let mut inputs = op.files.clone();
        if let Some(index) = op.with_index {
            inputs.push(index);
        }
        let args = serde_json::json!({
            "op": id,
            "tips": op.tips,
            "maxObjectBytes": self.max_object_bytes()?.to_string(),
            "withIndex": op.with_index.is_some(),
            "sha256": op.tips.first().is_some_and(|t| t.len() == 64),
        });
        match compute::start("verifyPacks", &args, &inputs) {
            Ok(run) => op.run = Some(run.to_string()),
            Err(e) => {
                op.state = "refused".into();
                op.reason = format!("could not start the verification run: {}", e);
            }
        }
        let _ = self.ops.insert(&u64::from(id), &op)?;
        Ok(())
    }

    /// Applies a verdict: on success the commits come from the verifier, the compare-and-swap
    /// and branch rules are checked again against the refs as they are now, and only then
    /// does anything move.
    fn finish_op(&mut self, id: u32, verdict: Verdict, index: Option<BlobRef>) -> app::Result<()> {
        let Some(mut op) = self.ops.get(&u64::from(id))? else { app::bail!(Error::NoSuchOp { id }) };
        if op.state != "verifying" {
            return Ok(());
        }
        let refuse = |op: &mut Op, reason: String| {
            op.state = "refused".into();
            op.reason = reason;
        };
        if !verdict.ok {
            refuse(&mut op, verdict.reason);
        } else if index.is_none() {
            refuse(&mut op, "the verifier wrote no index".into());
        } else if op.kind == "compact" {
            if self.is_prefix(&op.replaces)? {
                let ts = env::time_now();
                let new = op.packs.iter().map(|p| Pack { pusher: op.pusher.clone(), ts, ..p.clone() }).collect();
                let _ = self.apply_compact(&op.replaces, new)?;
                if let Some(i) = index {
                    self.index.set(&i)?;
                }
                op.state = "accepted".into();
            } else {
                refuse(&mut op, "the manifest changed during verification".into());
            }
        } else {
            let fresh: HashMap<String, Commit> = verdict.commits.iter().map(|c| (c.oid.clone(), Commit {
                parents: c.parents.clone(), author: c.author.clone(), email: c.email.clone(), time: c.time, subject: c.subject.clone(),
            })).collect();
            let mut statuses = Vec::new();
            for u in &op.updates {
                let ru = RefUpdate { name: u.name.clone(), old: u.old.clone(), new: u.new.clone(), force: u.force };
                statuses.push((u.name.clone(), self.check_update(&ru, &fresh)?));
            }
            if statuses.iter().all(|(_, st)| st == "ok") {
                let packs = op.packs.iter().map(|p| (p.pack, p.idx, p.size)).collect();
                self.apply_push(op.pusher.clone(), packs, &fresh, op.updates.clone(), true)?;
                if let Some(i) = index {
                    self.index.set(&i)?;
                }
                op.state = "accepted".into();
                op.refs = statuses;
            } else {
                op.refs = fail_others(statuses);
                refuse(&mut op, "a ref update was refused".into());
            }
        }
        // The sealed copies are no longer needed: dropping the reference lets them go.
        op.files.clear();
        let _ = self.ops.insert(&u64::from(id), &op)?;
        env::emit(Event::Verified { id, state: op.state.clone(), reason: op.reason.clone() }, Audience::All)?;
        Ok(())
    }

    fn apply_push(
        &mut self,
        pusher: String,
        packs: Vec<(BlobRef, BlobRef, u64)>,
        fresh: &HashMap<String, Commit>,
        updates: Vec<PendingUpdate>,
        verified: bool,
    ) -> app::Result<()> {
        let ts = env::time_now();
        for (pack, idx, size) in packs {
            let _ = self.packs.push(&Pack { pack, idx, size, pusher: pusher.clone(), ts })?;
        }
        let mut added = 0u32;
        for (oid, c) in fresh {
            if !self.commits.contains(oid)? {
                let _ = self.commits.insert(oid, c)?;
                added += 1;
            }
        }
        let mut records = Vec::with_capacity(updates.len());
        for u in updates {
            match &u.new {
                Some(new) => {
                    let _ = self.refs.insert(&u.name, new)?;
                }
                None => {
                    let _ = self.refs.remove(&u.name)?;
                }
            }
            records.push(UpdateRecord { name: u.name, old: u.old, new: u.new });
        }
        let head = self.head()?;
        if records.iter().any(|r| r.name == head && r.new.is_some()) {
            let mut mentioned: Vec<(String, String)> = fresh.iter().map(|(oid, c)| (oid.clone(), c.subject.clone())).collect();
            mentioned.sort();
            self.close_referenced_issues(&pusher, &mentioned)?;
        }
        let names = records.iter().map(|r| r.name.clone()).collect();
        let _ = self.pushes.push(&PushRecord { pusher: pusher.clone(), ts, updates: records, commits: added, verified })?;
        env::emit(Event::Pushed { pusher, refs: names, commits: added }, Audience::All)?;
        Ok(())
    }

    fn apply_compact(&mut self, replaces: &[BlobRef], packs: Vec<Pack>) -> app::Result<u32> {
        let current: Vec<Pack> = self.packs.iter().collect::<Result<_, _>>()?;
        let _ = self.packs.clear()?;
        for pack in &packs {
            let _ = self.packs.push(pack)?;
        }
        for p in &current[replaces.len()..] {
            let _ = self.packs.push(p)?;
        }
        let epoch = self.epoch.get()?.unwrap_or(0) + 1;
        self.epoch.set(&epoch)?;
        let packs = u32::try_from(self.packs.len()?).unwrap_or(u32::MAX);
        env::emit(Event::Compacted { epoch, packs }, Audience::All)?;
        Ok(epoch)
    }

    fn issue_row(&self, number: u32) -> app::Result<Issue> {
        match self.issues.get(&u64::from(number))? {
            Some(i) => Ok(i),
            None => app::bail!(Error::NoSuchIssue { number }),
        }
    }

    fn issue_event(
        &mut self,
        number: u32,
        who: &str,
        kind: &str,
        body: String,
        change: impl FnOnce(&mut Issue) -> app::Result<()>,
    ) -> app::Result<()> {
        let mut issue = self.issue_row(number)?;
        change(&mut issue)?;
        issue.events.push(PullEvent { who: who.to_owned(), kind: kind.to_owned(), body, ts: env::time_now(), path: None, line: None });
        let _ = self.issues.insert(&u64::from(number), &issue)?;
        env::emit(Event::IssueChanged { number, kind: kind.to_owned(), by: who.to_owned() }, Audience::All)?;
        Ok(())
    }

    /// Closes the issues that commits arriving on the default branch name with "fixes #N",
    /// "closes #N" or "resolves #N".
    fn close_referenced_issues(&mut self, pusher: &str, commits: &[(String, String)]) -> app::Result<()> {
        for (oid, subject) in commits {
            let lower = subject.to_lowercase();
            for word in ["fixes #", "fixed #", "closes #", "closed #", "resolves #", "resolved #", "fix #", "close #"] {
                let mut rest = lower.as_str();
                while let Some(at) = rest.find(word) {
                    rest = &rest[at + word.len()..];
                    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                    let Ok(number) = digits.parse::<u32>() else { continue };
                    if let Some(i) = self.issues.get(&u64::from(number))? {
                        if i.state == "open" {
                            let body = format!("closed by commit {oid}");
                            self.issue_event(number, pusher, "closed", body, |i| {
                                i.state = "closed".into();
                                Ok(())
                            })?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn pull_row(&self, number: u32) -> app::Result<Pull> {
        match self.pulls.get(&u64::from(number))? {
            Some(p) => Ok(p),
            None => app::bail!(Error::NoSuchPull { number }),
        }
    }

    fn head(&self) -> app::Result<String> {
        Ok(self.head.get()?.unwrap_or_else(|| "refs/heads/main".to_owned()))
    }

    /// A ref name (full, or a short branch or tag name) or a commit id, to a commit id.
    fn resolve(&self, start: &str) -> app::Result<Option<String>> {
        for name in [start.to_owned(), format!("refs/heads/{start}"), format!("refs/tags/{start}")] {
            if let Some(oid) = self.refs.get(&name)? {
                return Ok(Some(oid));
            }
        }
        if start == "HEAD" {
            let head = self.head()?;
            return Ok(self.refs.get(&head)?);
        }
        Ok(valid_oid(start).then(|| start.to_owned()))
    }

    fn parents_of(&self, oid: &str, fresh: &HashMap<String, Commit>) -> app::Result<Option<Vec<String>>> {
        if let Some(c) = fresh.get(oid) {
            return Ok(Some(c.parents.clone()));
        }
        Ok(self.commits.get(&oid.to_owned())?.map(|c| c.parents))
    }

    fn known(&self, oid: &str, fresh: &HashMap<String, Commit>) -> app::Result<bool> {
        Ok(fresh.contains_key(oid) || self.commits.contains(&oid.to_owned())?)
    }

    /// Every commit reachable from `tip`, and whether the walk hit its limit.
    fn reachable(&self, tip: &str, fresh: &HashMap<String, Commit>) -> app::Result<(HashSet<String>, bool)> {
        let mut seen = HashSet::new();
        let mut stack = vec![tip.to_owned()];
        while let Some(oid) = stack.pop() {
            if !seen.insert(oid.clone()) {
                continue;
            }
            if seen.len() > WALK_LIMIT {
                return Ok((seen, true));
            }
            if let Some(parents) = self.parents_of(&oid, fresh)? {
                stack.extend(parents);
            }
        }
        Ok((seen, false))
    }

    /// Whether `ancestor` is reachable from `tip`; `None` when the walk hit its limit first.
    fn descends(&self, tip: &str, ancestor: &str, fresh: &HashMap<String, Commit>) -> app::Result<Option<bool>> {
        let mut seen = HashSet::new();
        let mut stack = vec![tip.to_owned()];
        while let Some(oid) = stack.pop() {
            if oid == ancestor {
                return Ok(Some(true));
            }
            if !seen.insert(oid.clone()) {
                continue;
            }
            if seen.len() > WALK_LIMIT {
                return Ok(None);
            }
            if let Some(parents) = self.parents_of(&oid, fresh)? {
                stack.extend(parents);
            }
        }
        Ok(Some(false))
    }

    fn check_update(&self, u: &RefUpdate, fresh: &HashMap<String, Commit>) -> app::Result<String> {
        let status = |s: &str| Ok(s.to_owned());
        if !valid_ref(&u.name) {
            return status("invalid ref");
        }
        for oid in u.old.iter().chain(u.new.iter()) {
            if !valid_oid(oid) {
                return status("invalid ref");
            }
        }
        let current = self.refs.get(&u.name)?;
        if current != u.old {
            return status("fetch first");
        }
        let protected = self.protected.contains(&u.name)?;
        let is_branch = u.name.starts_with("refs/heads/");
        match (&u.old, &u.new) {
            (None, None) => status("ok"),
            (Some(_), None) => status(if protected { "protected" } else { "ok" }),
            (None, Some(new)) => {
                if is_branch && !self.known(new, fresh)? {
                    return status("unknown commit");
                }
                status("ok")
            }
            (Some(old), Some(new)) => {
                if !is_branch {
                    return status(if u.force && !protected { "ok" } else { "already exists" });
                }
                if !self.known(new, fresh)? {
                    return status("unknown commit");
                }
                if u.force && !protected {
                    return status("ok");
                }
                match self.descends(new, old, fresh)? {
                    Some(true) => status("ok"),
                    Some(false) => status(if protected { "protected" } else { "non-fast-forward" }),
                    None => status("too deep"),
                }
            }
        }
    }
}

fn to_commit(c: &CommitIn) -> Commit {
    Commit {
        parents: c.parents.clone(),
        author: c.author.clone(),
        email: c.email.clone(),
        time: c.time,
        subject: c.subject.chars().take(200).collect(),
    }
}

fn view_of(oid: String, c: Commit) -> CommitView {
    CommitView { oid, parents: c.parents, author: c.author, email: c.email, time: c.time, subject: c.subject }
}

fn fail_others(statuses: Vec<(String, String)>) -> Vec<(String, String)> {
    statuses.into_iter().map(|(n, st)| (n, if st == "ok" { "atomic push failed".to_owned() } else { st })).collect()
}

impl From<verify::CommitInfo> for VerifiedCommit {
    fn from(c: verify::CommitInfo) -> Self {
        Self { oid: c.oid, parents: c.parents, author: c.author, email: c.email, time: c.time, subject: c.subject }
    }
}

fn clean_labels(labels: Vec<String>) -> app::Result<Vec<String>> {
    let mut out: Vec<String> = labels.into_iter().map(|l| l.trim().to_lowercase()).filter(|l| !l.is_empty()).collect();
    if out.iter().any(|l| l.chars().count() > 50) || out.len() > 20 {
        app::bail!(Error::BadIssue { message: "a label is 1 to 50 characters, at most 20 labels".to_owned() });
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// A run's result as the node hands it to the result method: the compute method's JSON,
/// base64-encoded (plain JSON is taken too).
fn decode_verdict(result: &str) -> Result<Verdict, String> {
    use base64::Engine as _;
    match base64::engine::general_purpose::STANDARD.decode(result.trim()) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(_) => serde_json::from_str(result).map_err(|e| e.to_string()),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod verdict_tests {
    #[test]
    fn a_verdict_decodes_from_the_nodes_base64_and_from_plain_json() {
        use base64::Engine as _;
        let json = r#"{"op":3,"ok":true,"reason":"","commits":[],"objects":9}"#;
        let b64 = base64::engine::general_purpose::STANDARD.encode(json);
        assert_eq!(super::decode_verdict(&b64).unwrap().op, 3);
        assert_eq!(super::decode_verdict(json).unwrap().objects, 9);
    }
}
