//! Verified pushes (design doc, section 11) on the real engine, with real git packs. The
//! harness runs no compute, so these use mode `external`: the test plays the platform's
//! verifier with the same code a compute run executes (`git_repo::verify`).

#![cfg(not(target_arch = "wasm32"))]

mod common;

use std::path::Path;
use std::process::Command;

use calimero_sdk::testing::{Failure, TestApp};
use calimero_sdk::BlobRef;
use common::repo;
use git_repo::verify;
use serde_json::{json, Value};

fn git(dir: &Path, args: &[&str], input: Option<&str>) -> String {
    use std::io::Write as _;
    let mut c = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Bob").env("GIT_AUTHOR_EMAIL", "bob@example.com")
        .env("GIT_COMMITTER_NAME", "Bob").env("GIT_COMMITTER_EMAIL", "bob@example.com")
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
        .spawn().expect("git");
    if let Some(i) = input {
        c.stdin.as_mut().unwrap().write_all(i.as_bytes()).unwrap();
    }
    let out = c.wait_with_output().unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn pack_of(dir: &Path, revs: &str) -> (Vec<u8>, Vec<u8>) {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("p");
    let h = git(dir, &["pack-objects", "--revs", "-q", base.to_str().unwrap()], Some(revs));
    let pack = std::fs::read(tmp.path().join(format!("p-{h}.pack"))).unwrap();
    let idx = std::fs::read(tmp.path().join(format!("p-{h}.idx"))).unwrap();
    (pack, idx)
}

/// Uploads a pack as a blob, its index as a blob, and the pack again as a sealed file.
fn upload(t: &mut TestApp, (pack, idx): &(Vec<u8>, Vec<u8>), who: &str) -> Value {
    let p = t.upload_blob(pack, "application/x-git-packed-objects");
    let i = t.upload_blob(idx, "application/x-git-packed-objects-toc");
    let f = t.add_file_by(pack, who);
    json!({ "pack": p, "idx": i, "file": f })
}

/// Plays the external verifier for every waiting operation.
fn run_verifier(t: &mut TestApp) -> Vec<Value> {
    let work = t.as_("owner").view("pendingWork", json!({})).unwrap();
    let mut delivered = Vec::new();
    for w in work.as_array().unwrap() {
        let read = |t: &TestApp, id: &str| t.file(&BlobRef::parse(id).unwrap()).expect("file");
        let packs: Vec<Vec<u8>> = w["files"].as_array().unwrap().iter().map(|f| read(t, f.as_str().unwrap())).collect();
        let index = w["index"].as_str().map(|i| read(t, i)).unwrap_or_default();
        let tips: Vec<String> = w["tips"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_owned()).collect();
        let max: u64 = w["maxObjectBytes"].as_str().unwrap().parse().unwrap();
        let (verdict, index) = match verify::verify(&packs, &index, &tips, max, verify::Format::Sha1) {
            Ok(v) => {
                let commits: Vec<Value> = v.commits.iter().map(|c| json!({
                    "oid": c.oid, "parents": c.parents, "author": c.author, "email": c.email, "time": c.time.to_string(), "subject": c.subject,
                })).collect();
                let idx = t.add_file(&v.new_index);
                (json!({ "op": w["id"], "ok": true, "reason": "", "commits": commits, "objects": v.objects }), json!(idx))
            }
            Err(reason) => (json!({ "op": w["id"], "ok": false, "reason": reason, "commits": [], "objects": 0 }), Value::Null),
        };
        t.system().call("deliverVerdict", json!({ "verdict": verdict, "index": index })).unwrap();
        delivered.push(t.as_("bob").view("opStatus", json!({ "id": w["id"] })).unwrap());
    }
    delivered
}

fn verified_repo() -> (TestApp, tempfile::TempDir) {
    let mut t = repo();
    t.as_("ada").call("setVerification", json!({ "mode": "external", "maxObjectBytes": "1000000" })).unwrap();
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"], None);
    (t, dir)
}

fn commit(dir: &Path, file: &str, body: &str, msg: &str) -> String {
    std::fs::write(dir.join(file), body).unwrap();
    git(dir, &["add", "-A"], None);
    git(dir, &["commit", "-qm", msg], None);
    git(dir, &["rev-parse", "HEAD"], None)
}

#[test]
fn a_verified_push_moves_refs_only_after_the_verdict_with_the_verifiers_commits() {
    let (mut t, dir) = verified_repo();
    let c1 = commit(dir.path(), "a.txt", "one\n", "First");
    let p = upload(&mut t, &pack_of(dir.path(), "main\n"), "bob");
    let op = t
        .as_("bob")
        .call("proposePush", json!({ "packs": [p], "updates": [{ "name": "refs/heads/main", "old": null, "new": c1, "force": false }] }))
        .unwrap();
    assert_eq!(op["state"], json!("verifying"));
    assert_eq!(t.as_("bob").view("refs", json!({})).unwrap()["refs"], json!([]), "nothing moves before the verdict");

    let done = run_verifier(&mut t);
    assert_eq!(done[0]["state"], json!("accepted"), "{}", done[0]);
    assert_eq!(t.as_("bob").view("refs", json!({})).unwrap()["refs"][0]["oid"], json!(c1));
    let meta = t.as_("bob").view("commit", json!({ "oid": c1 })).unwrap();
    assert_eq!((meta["subject"].clone(), meta["author"].clone()), (json!("First"), json!("Bob")));
    assert_eq!(t.as_("bob").view("activity", json!({ "limit": 1 })).unwrap()[0]["verified"], json!(true));
    assert_eq!(t.as_("bob").view("settings", json!({})).unwrap()["verifiedBaseline"], json!(true));

    // An incremental push verifies against the index the first one left.
    let c2 = commit(dir.path(), "b.txt", "two\n", "Second");
    let p = upload(&mut t, &pack_of(dir.path(), &format!("main\n^{c1}\n")), "bob");
    t.as_("bob")
        .call("proposePush", json!({ "packs": [p], "updates": [{ "name": "refs/heads/main", "old": c1, "new": c2, "force": false }] }))
        .unwrap();
    assert_eq!(run_verifier(&mut t)[0]["state"], json!("accepted"));
    assert_eq!(t.as_("bob").view("log", json!({ "start": "main", "skip": 0, "limit": 5 })).unwrap().as_array().unwrap().len(), 2);
}

#[test]
fn a_push_whose_objects_are_missing_is_refused_and_moves_nothing() {
    let (mut t, dir) = verified_repo();
    let c1 = commit(dir.path(), "a.txt", "one\n", "First");
    let c2 = commit(dir.path(), "b.txt", "two\n", "Second");
    // Only the second commit's objects: the first commit (its parent) is in no pack.
    let p = upload(&mut t, &pack_of(dir.path(), &format!("main\n^{c1}\n")), "bob");
    t.as_("bob")
        .call("proposePush", json!({ "packs": [p], "updates": [{ "name": "refs/heads/main", "old": null, "new": c2, "force": false }] }))
        .unwrap();
    let done = run_verifier(&mut t);
    assert_eq!(done[0]["state"], json!("refused"));
    assert!(done[0]["reason"].as_str().unwrap().contains("neither in the push nor in the repository"), "{}", done[0]);
    assert_eq!(t.as_("bob").view("refs", json!({})).unwrap()["refs"], json!([]));
    assert_eq!(t.as_("bob").view("packsSince", json!({ "epoch": 0, "from": 0 })).unwrap()["total"], json!(0));
}

#[test]
fn a_ref_that_moved_during_verification_refuses_the_push() {
    let (mut t, dir) = verified_repo();
    let c1 = commit(dir.path(), "a.txt", "one\n", "First");
    let p = upload(&mut t, &pack_of(dir.path(), "main\n"), "bob");
    let up = |old: Option<&str>, new: &str| json!({ "name": "refs/heads/main", "old": old, "new": new, "force": false });
    t.as_("bob").call("proposePush", json!({ "packs": [p.clone()], "updates": [up(None, &c1)] })).unwrap();
    t.as_("cy").call("proposePush", json!({ "packs": [p], "updates": [up(None, &c1)] })).unwrap();
    let done = run_verifier(&mut t);
    // Both verify, but only the first verdict finds main where its push expected it.
    assert_eq!(done[0]["state"], json!("accepted"));
    assert_eq!(done[1]["state"], json!("refused"));
    assert_eq!(done[1]["refs"][0]["status"], json!("fetch first"));
}

#[test]
fn verified_mode_refuses_unverified_objects_spoofed_verdicts_and_mismatched_copies() {
    let (mut t, dir) = verified_repo();
    let c1 = commit(dir.path(), "a.txt", "one\n", "First");
    let packed = pack_of(dir.path(), "main\n");
    let p = upload(&mut t, &packed, "bob");
    // The plain push with objects is closed.
    let err = t
        .as_("bob")
        .call("push", json!({ "packs": [{ "pack": p["pack"], "idx": p["idx"] }], "commits": [], "updates": [{ "name": "refs/heads/main", "old": null, "new": c1, "force": false }] }))
        .unwrap_err();
    assert!(matches!(err, Failure::App { ref code, .. } if code == "VerificationRequired"), "{err:?}");
    // A sealed copy with other bytes than the blob.
    let other = t.add_file_by(b"not the pack", "bob");
    let err = t
        .as_("bob")
        .call("proposePush", json!({ "packs": [{ "pack": p["pack"], "idx": p["idx"], "file": other }], "updates": [] }))
        .unwrap_err();
    assert!(matches!(err, Failure::App { ref code, .. } if code == "FileMismatch"), "{err:?}");
    // Nobody but the platform delivers verdicts.
    t.as_("bob").call("proposePush", json!({ "packs": [p], "updates": [{ "name": "refs/heads/main", "old": null, "new": c1, "force": false }] })).unwrap();
    let fake = json!({ "verdict": { "op": 1, "ok": true, "reason": "", "commits": [], "objects": 0 }, "index": null });
    let err = t.as_("ada").call("deliverVerdict", fake).unwrap_err();
    assert!(matches!(err, Failure::App { ref code, .. } if code == "NotSystem"), "{err:?}");
}

#[test]
fn turning_verification_on_later_needs_a_verified_compaction_as_baseline() {
    let mut t = repo();
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"], None);
    let c1 = commit(dir.path(), "a.txt", "one\n", "First");
    let (pack, idx) = pack_of(dir.path(), "main\n");
    let (bp, bi) = (t.upload_blob(&pack, "x"), t.upload_blob(&idx, "y"));
    let r = t.as_("bob").call("push", json!({
        "packs": [{ "pack": bp, "idx": bi }],
        "commits": [{ "oid": c1, "parents": [], "author": "Bob", "email": "b@e", "time": "1", "subject": "First" }],
        "updates": [{ "name": "refs/heads/main", "old": null, "new": c1, "force": false }],
    })).unwrap();
    assert_eq!(r["ok"], json!(true));
    t.as_("ada").call("setVerification", json!({ "mode": "external", "maxObjectBytes": null })).unwrap();

    let c2 = commit(dir.path(), "b.txt", "two\n", "Second");
    let p = upload(&mut t, &pack_of(dir.path(), &format!("main\n^{c1}\n")), "bob");
    let op = t.as_("bob").call("proposePush", json!({ "packs": [p], "updates": [{ "name": "refs/heads/main", "old": c1, "new": c2, "force": false }] })).unwrap();
    assert_eq!(op["state"], json!("refused"));
    assert!(op["reason"].as_str().unwrap().contains("git mero compact"));

    // The baseline: everything main needs, in one pack, verified with no index.
    let full = upload(&mut t, &pack_of(dir.path(), &format!("{c1}\n")), "bob");
    let op = t.as_("bob").call("proposeCompact", json!({ "replaces": [bp], "packs": [full] })).unwrap();
    assert_eq!(op["state"], json!("verifying"));
    assert_eq!(run_verifier(&mut t)[0]["state"], json!("accepted"));
    let s = t.as_("bob").view("settings", json!({})).unwrap();
    assert_eq!((s["verifiedBaseline"].clone(), s["epoch"].clone()), (json!(true), json!(1)));
    let p = upload(&mut t, &pack_of(dir.path(), &format!("main\n^{c1}\n")), "bob");
    t.as_("bob").call("proposePush", json!({ "packs": [p], "updates": [{ "name": "refs/heads/main", "old": c1, "new": c2, "force": false }] })).unwrap();
    assert_eq!(run_verifier(&mut t)[0]["state"], json!("accepted"));
}
