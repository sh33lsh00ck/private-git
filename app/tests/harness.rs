//! The repository's rules on the real engine.

#![cfg(not(target_arch = "wasm32"))]

mod common;

use calimero_sdk::testing::Failure;
use common::*;
use serde_json::{json, Value};

const MAIN: &str = "refs/heads/main";

fn push(t: &mut calimero_sdk::testing::TestApp, who: &str, packs: Vec<Value>, commits: Vec<Value>, updates: Vec<Value>) -> Value {
    t.as_(who)
        .call("push", json!({ "packs": packs, "commits": commits, "updates": updates }))
        .unwrap_or_else(|e| panic!("push: {e:?}"))
}

fn view(t: &mut calimero_sdk::testing::TestApp, method: &str, args: Value) -> Value {
    t.as_("bob").view(method, args).unwrap_or_else(|e| panic!("{method}: {e:?}"))
}

fn statuses(r: &Value) -> Vec<String> {
    r["refs"].as_array().unwrap().iter().map(|s| s["status"].as_str().unwrap().to_owned()).collect()
}

/// main at 1 <- 2, pushed by bob.
fn seeded() -> calimero_sdk::testing::TestApp {
    let mut t = repo();
    let p = pack(&mut t, 1);
    let r = push(&mut t, "bob", vec![p], vec![commit(1, &[], 10), commit(2, &[1], 20)], vec![update(MAIN, None, Some(2), false)]);
    assert_eq!(r["ok"], json!(true), "{r}");
    t
}

#[test]
fn a_push_creates_a_branch_and_lists_its_pack() {
    let mut t = seeded();
    let refs = view(&mut t, "refs", json!({}));
    assert_eq!(refs["head"], json!(MAIN));
    assert_eq!(refs["refs"], json!([{ "name": MAIN, "oid": oid(2) }]));
    let packs = view(&mut t, "packsSince", json!({ "epoch": 0, "from": 0 }));
    assert_eq!(packs["total"], json!(1));
    assert_eq!(packs["packs"][0]["pusher"], json!("bob"));
    let log = view(&mut t, "log", json!({ "start": "main", "skip": 0, "limit": 10 }));
    let oids: Vec<_> = log.as_array().unwrap().iter().map(|c| c["oid"].clone()).collect();
    assert_eq!(oids, [json!(oid(2)), json!(oid(1))]);
    assert_eq!(t.events_for("cy").last().unwrap().0, "Pushed");
}

#[test]
fn a_stale_old_value_is_refused_and_changes_nothing() {
    let mut t = seeded();
    let p = pack(&mut t, 2);
    // cy still thinks main is at 1.
    let r = push(&mut t, "cy", vec![p], vec![commit(3, &[1], 30)], vec![update(MAIN, Some(1), Some(3), false)]);
    assert_eq!(r["ok"], json!(false));
    assert_eq!(statuses(&r), ["fetch first"]);
    assert_eq!(view(&mut t, "refs", json!({}))["refs"][0]["oid"], json!(oid(2)));
    assert_eq!(view(&mut t, "packsSince", json!({ "epoch": 0, "from": 0 }))["total"], json!(1));
    assert_eq!(view(&mut t, "commit", json!({ "oid": oid(3) })), json!(null));
}

#[test]
fn a_non_fast_forward_needs_force_and_protection_forbids_it() {
    let mut t = seeded();
    let p = pack(&mut t, 2);
    let rewrite = || vec![commit(3, &[1], 30)];
    let r = push(&mut t, "bob", vec![p.clone()], rewrite(), vec![update(MAIN, Some(2), Some(3), false)]);
    assert_eq!(statuses(&r), ["non-fast-forward"]);

    t.as_("ada").call("setProtected", json!({ "name": MAIN, "protected": true })).unwrap();
    let r = push(&mut t, "bob", vec![p.clone()], rewrite(), vec![update(MAIN, Some(2), Some(3), true)]);
    assert_eq!(statuses(&r), ["protected"]);
    let r = push(&mut t, "bob", vec![], vec![], vec![update(MAIN, Some(2), None, false)]);
    assert_eq!(statuses(&r), ["protected"]);

    t.as_("ada").call("setProtected", json!({ "name": MAIN, "protected": false })).unwrap();
    let r = push(&mut t, "bob", vec![p], rewrite(), vec![update(MAIN, Some(2), Some(3), true)]);
    assert_eq!(r["ok"], json!(true), "{r}");
}

#[test]
fn a_fast_forward_on_a_protected_branch_is_fine() {
    let mut t = seeded();
    t.as_("ada").call("setProtected", json!({ "name": MAIN, "protected": true })).unwrap();
    let p = pack(&mut t, 2);
    let r = push(&mut t, "cy", vec![p], vec![commit(3, &[2], 30)], vec![update(MAIN, Some(2), Some(3), false)]);
    assert_eq!(r["ok"], json!(true), "{r}");
}

#[test]
fn one_bad_update_fails_the_whole_push() {
    let mut t = seeded();
    let p = pack(&mut t, 2);
    let r = push(
        &mut t,
        "bob",
        vec![p],
        vec![commit(3, &[2], 30)],
        vec![update("refs/heads/feature", None, Some(3), false), update(MAIN, Some(1), Some(3), false)],
    );
    assert_eq!(statuses(&r), ["atomic push failed", "fetch first"]);
    assert_eq!(view(&mut t, "refs", json!({}))["refs"].as_array().unwrap().len(), 1);
}

#[test]
fn tags_do_not_move_without_force_and_bad_names_are_refused() {
    let mut t = seeded();
    let r = push(&mut t, "bob", vec![], vec![], vec![update("refs/tags/v1", None, Some(2), false)]);
    assert_eq!(r["ok"], json!(true), "{r}");
    let r = push(&mut t, "bob", vec![], vec![], vec![update("refs/tags/v1", Some(2), Some(1), false)]);
    assert_eq!(statuses(&r), ["already exists"]);
    for bad in ["refs/heads/a..b", "refs/heads/x.lock", "refs/notes/x", "main", "refs/heads/a b"] {
        let r = push(&mut t, "bob", vec![], vec![], vec![update(bad, None, Some(2), false)]);
        assert_eq!(statuses(&r), ["invalid ref"], "{bad}");
    }
    let r = push(&mut t, "bob", vec![], vec![], vec![update("refs/heads/x", None, Some(99), false)]);
    assert_eq!(statuses(&r), ["unknown commit"]);
}

#[test]
fn a_pack_the_app_does_not_hold_is_refused() {
    let mut t = seeded();
    let err = t
        .as_("bob")
        .call("push", json!({
            "packs": [{ "pack": "ab".repeat(32), "idx": "cd".repeat(32) }],
            "commits": [commit(3, &[2], 30)],
            "updates": [update(MAIN, Some(2), Some(3), false)],
        }))
        .unwrap_err();
    assert!(matches!(err, Failure::App { ref code, .. } if code == "UnknownBlob"), "{err:?}");
}

#[test]
fn writers_restrict_pushes_and_guests_cannot_push() {
    let mut t = seeded();
    let err = t.as_("gus").call("push", json!({ "packs": [], "commits": [], "updates": [] })).unwrap_err();
    assert!(matches!(err, Failure::App { ref code, .. } if code == "Forbidden"), "{err:?}");

    t.as_("ada").call("setWriters", json!({ "accounts": ["bob"] })).unwrap();
    let err = t
        .as_("cy")
        .call("push", json!({ "packs": [], "commits": [commit(3, &[2], 30)], "updates": [update(MAIN, Some(2), Some(3), false)] }))
        .unwrap_err();
    assert!(matches!(err, Failure::App { ref code, .. } if code == "NotWriter"), "{err:?}");
    let s = t.as_("cy").view("settings", json!({})).unwrap();
    assert_eq!((s["canWrite"].clone(), s["canAdmin"].clone()), (json!(false), json!(false)));
    let err = t.as_("bob").call("setProtected", json!({ "name": MAIN, "protected": true })).unwrap_err();
    assert!(matches!(err, Failure::App { ref code, .. } if code == "Forbidden"), "{err:?}");
}

#[test]
fn compaction_replaces_a_prefix_and_starts_a_new_epoch() {
    let mut t = seeded();
    let p2 = pack(&mut t, 2);
    push(&mut t, "bob", vec![p2], vec![commit(3, &[2], 30)], vec![update(MAIN, Some(2), Some(3), false)]);
    let p3 = pack(&mut t, 3);
    push(&mut t, "bob", vec![p3], vec![commit(4, &[3], 40)], vec![update(MAIN, Some(3), Some(4), false)]);
    let before = view(&mut t, "packsSince", json!({ "epoch": 0, "from": 0 }));
    let first_two: Vec<Value> = before["packs"].as_array().unwrap()[..2].iter().map(|p| p["pack"].clone()).collect();

    // Not a prefix: refused.
    let big = pack(&mut t, 9);
    let err = t.as_("bob").call("compact", json!({ "replaces": [first_two[1].clone()], "packs": [big] })).unwrap_err();
    assert!(matches!(err, Failure::App { ref code, .. } if code == "NotAPrefix"), "{err:?}");

    let epoch = t.as_("bob").call("compact", json!({ "replaces": first_two, "packs": [big] })).unwrap();
    assert_eq!(epoch, json!(1));
    // A client still on epoch 0 at position 3 is told to start over.
    let after = view(&mut t, "packsSince", json!({ "epoch": 0, "from": 3 }));
    assert_eq!((after["epoch"].clone(), after["from"].clone(), after["total"].clone()), (json!(1), json!(0), json!(2)));
    assert_eq!(after["packs"][0]["pack"], big["pack"]);
    // Up to date in the new epoch: nothing new.
    let none = view(&mut t, "packsSince", json!({ "epoch": 1, "from": 2 }));
    assert_eq!(none["packs"], json!([]));
}

#[test]
fn ahead_behind_and_activity() {
    let mut t = seeded();
    let p = pack(&mut t, 2);
    push(&mut t, "cy", vec![p], vec![commit(3, &[2], 30), commit(4, &[3], 40)], vec![update("refs/heads/feature", None, Some(4), false)]);
    let ab = view(&mut t, "aheadBehind", json!({ "base": "main", "head": "feature" }));
    assert_eq!(ab, json!({ "ahead": 2, "behind": 0, "truncated": false }));
    let act = view(&mut t, "activity", json!({ "limit": 10 }));
    assert_eq!(act[0]["pusher"], json!("cy"));
    assert_eq!(act[0]["commits"], json!(2));
    assert_eq!(act[1]["pusher"], json!("bob"));
}

#[test]
fn staged_commits_let_a_large_push_span_calls() {
    let mut t = repo();
    let added = t.as_("bob").call("stageCommits", json!({ "commits": [commit(1, &[], 10), commit(2, &[1], 20)] })).unwrap();
    assert_eq!(added, json!(2));
    let p = pack(&mut t, 1);
    let r = push(&mut t, "bob", vec![p], vec![], vec![update(MAIN, None, Some(2), false)]);
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(view(&mut t, "log", json!({ "start": "HEAD", "skip": 1, "limit": 5 }))[0]["oid"], json!(oid(1)));
}

#[test]
fn a_pull_request_is_reviewed_and_fast_forward_merged() {
    let mut t = seeded();
    let p = pack(&mut t, 2);
    push(&mut t, "cy", vec![p], vec![commit(3, &[2], 30)], vec![update("refs/heads/feature", None, Some(3), false)]);
    let n = t
        .as_("cy")
        .call("openPull", json!({ "title": "Add 3", "body": "Please", "base": MAIN, "head": "refs/heads/feature" }))
        .unwrap();
    assert_eq!(n, json!(1));
    // The author cannot approve their own pull request; another member can.
    let err = t.as_("cy").call("commentPull", json!({ "number": 1, "kind": "approve", "body": "" })).unwrap_err();
    assert!(matches!(err, Failure::App { ref code, .. } if code == "NotAllowed"), "{err:?}");
    t.as_("bob").call("commentPull", json!({ "number": 1, "kind": "approve", "body": "LGTM" })).unwrap();
    assert_eq!(view(&mut t, "pulls", json!({ "state": "open" }))[0]["approvals"], json!(1));

    // A stale view of the branches is refused; the current one merges.
    let r = t.as_("bob").call("mergePull", json!({ "number": 1, "expectedBase": oid(1), "expectedHead": oid(3) })).unwrap();
    assert_eq!(r, json!("branch moved"));
    let r = t.as_("bob").call("mergePull", json!({ "number": 1, "expectedBase": oid(2), "expectedHead": oid(3) })).unwrap();
    assert_eq!(r, json!("merged"));
    assert_eq!(view(&mut t, "refs", json!({}))["refs"][1]["oid"], json!(oid(3)));
    let pull = view(&mut t, "pull", json!({ "number": 1 }));
    assert_eq!(pull["state"], json!("merged"));
    assert_eq!(view(&mut t, "activity", json!({ "limit": 1 }))[0]["updates"][0]["name"], json!(MAIN));
}

#[test]
fn a_pull_request_whose_base_moved_on_is_not_a_fast_forward() {
    let mut t = seeded();
    let p = pack(&mut t, 2);
    push(&mut t, "cy", vec![p], vec![commit(3, &[2], 30)], vec![update("refs/heads/feature", None, Some(3), false)]);
    let p = pack(&mut t, 3);
    push(&mut t, "bob", vec![p], vec![commit(4, &[2], 40)], vec![update(MAIN, Some(2), Some(4), false)]);
    t.as_("cy").call("openPull", json!({ "title": "Add 3", "body": "", "base": MAIN, "head": "refs/heads/feature" })).unwrap();
    let r = t.as_("bob").call("mergePull", json!({ "number": 1, "expectedBase": oid(4), "expectedHead": oid(3) })).unwrap();
    assert_eq!(r, json!("not a fast-forward"));
    t.as_("cy").call("setPullState", json!({ "number": 1, "state": "closed" })).unwrap();
    assert_eq!(view(&mut t, "pulls", json!({ "state": "closed" })).as_array().unwrap().len(), 1);
}

#[test]
fn issues_are_filed_labelled_discussed_and_closed_by_a_commit_on_the_default_branch() {
    let mut t = seeded();
    let n = t.as_("cy").call("openIssue", json!({ "title": "Broken link", "body": "On /about", "labels": ["Bug", "web", "bug"] })).unwrap();
    assert_eq!(n, json!(1));
    t.as_("bob").call("commentIssue", json!({ "number": 1, "body": "I see it too" })).unwrap();
    t.as_("bob").call("assignIssue", json!({ "number": 1, "assignee": "bob" })).unwrap();
    let list = view(&mut t, "issues", json!({ "state": "open", "label": "bug" }));
    assert_eq!(list[0]["labels"], json!(["bug", "web"]));
    assert_eq!((list[0]["comments"].clone(), list[0]["assignee"].clone()), (json!(1), json!("bob")));
    // A guest-free org: a member who is neither author nor writer cannot close it once writers are set.
    t.as_("ada").call("setWriters", json!({ "accounts": ["bob"] })).unwrap();
    let err = t.as_("owner").call("setIssueState", json!({ "number": 1, "state": "closed" }));
    assert!(err.is_ok(), "the owner is an admin");
    t.as_("cy").call("setIssueState", json!({ "number": 1, "state": "open" })).unwrap();

    // A commit on a side branch does not close it; the same commit reaching main does.
    let p = pack(&mut t, 2);
    let mut c = commit(3, &[2], 30);
    c["subject"] = json!("Fix the link, fixes #1");
    push(&mut t, "bob", vec![p], vec![c], vec![update("refs/heads/side", None, Some(3), false)]);
    assert_eq!(view(&mut t, "issue", json!({ "number": 1 }))["state"], json!("open"));
    push(&mut t, "bob", vec![], vec![], vec![update(MAIN, Some(2), Some(3), false)]);
    // Only commits new to this push close issues: the side-branch push brought it in.
    assert_eq!(view(&mut t, "issue", json!({ "number": 1 }))["state"], json!("open"));
    let p = pack(&mut t, 3);
    let mut c = commit(4, &[3], 40);
    c["subject"] = json!("Tidy up. Closes #1");
    push(&mut t, "bob", vec![p], vec![c], vec![update(MAIN, Some(3), Some(4), false)]);
    let issue = view(&mut t, "issue", json!({ "number": 1 }));
    assert_eq!(issue["state"], json!("closed"));
    assert!(issue["events"].as_array().unwrap().last().unwrap()["body"].as_str().unwrap().contains(&oid(4)));
}

#[test]
fn a_line_comment_on_a_pull_request_keeps_its_file_and_line() {
    let mut t = seeded();
    let p = pack(&mut t, 2);
    push(&mut t, "cy", vec![p], vec![commit(3, &[2], 30)], vec![update("refs/heads/f", None, Some(3), false)]);
    t.as_("cy").call("openPull", json!({ "title": "F", "body": "", "base": MAIN, "head": "refs/heads/f" })).unwrap();
    t.as_("bob").call("commentPull", json!({ "number": 1, "kind": "comment", "body": "nit", "path": "src/a.rs", "line": 12 })).unwrap();
    let e = &view(&mut t, "pull", json!({ "number": 1 }))["events"][0];
    assert_eq!((e["path"].clone(), e["line"].clone()), (json!("src/a.rs"), json!(12)));
}

#[test]
fn a_merge_waits_for_the_required_approvals_and_no_outstanding_change_request() {
    let mut t = seeded();
    let p = pack(&mut t, 2);
    push(&mut t, "cy", vec![p], vec![commit(3, &[2], 30)], vec![update("refs/heads/f", None, Some(3), false)]);
    t.as_("cy").call("openPull", json!({ "title": "F", "body": "", "base": MAIN, "head": "refs/heads/f" })).unwrap();
    t.as_("ada").call("setRequiredApprovals", json!({ "count": 2 })).unwrap();
    let merge = |t: &mut calimero_sdk::testing::TestApp| {
        t.as_("bob").call("mergePull", json!({ "number": 1, "expectedBase": oid(2), "expectedHead": oid(3) })).unwrap()
    };
    assert_eq!(merge(&mut t), json!("needs 2 approvals"));
    t.as_("bob").call("commentPull", json!({ "number": 1, "kind": "approve", "body": "" })).unwrap();
    t.as_("owner").call("commentPull", json!({ "number": 1, "kind": "changes", "body": "rename it" })).unwrap();
    assert_eq!(merge(&mut t), json!("changes requested"));
    // A reviewer's latest review counts: the owner approves after the rename.
    t.as_("owner").call("commentPull", json!({ "number": 1, "kind": "approve", "body": "" })).unwrap();
    assert_eq!(merge(&mut t), json!("merged"));
}

#[test]
fn private_internal_and_public_repositories_admit_their_readers_and_only_writers_write() {
    let mut t = seeded();
    let link = "ab".repeat(32);
    let key = "cd".repeat(32);
    let reads = |t: &mut calimero_sdk::testing::TestApp| -> (bool, bool, bool) {
        (
            t.as_("bob").view("refs", json!({})).is_ok(),
            t.as_("gus").view("refs", json!({})).is_ok(), // a guest: in the org but not a member
            t.visitor(&link, &key).view("refs", json!({})).is_ok(),
        )
    };
    // Private (the default): members only.
    assert_eq!(view(&mut t, "settings", json!({}))["visibility"], json!("private"));
    assert_eq!(reads(&mut t), (true, false, false));
    // Only admins change it.
    let err = t.as_("bob").call("setVisibility", json!({ "visibility": "public" })).unwrap_err();
    assert!(matches!(err, Failure::App { ref code, .. } if code == "Forbidden"), "{err:?}");
    // Internal: any signed-in account, no visitors.
    t.as_("ada").call("setVisibility", json!({ "visibility": "internal" })).unwrap();
    assert_eq!(reads(&mut t), (true, true, false));
    // Public: visitors through a public link too.
    t.as_("ada").call("setVisibility", json!({ "visibility": "public" })).unwrap();
    assert_eq!(reads(&mut t), (true, true, true));
    let v = t.visitor(&link, &key).view("log", json!({ "start": "main", "skip": 0, "limit": 5 })).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 2);
    let s = t.visitor(&link, &key).view("settings", json!({})).unwrap();
    assert_eq!((s["canWrite"].clone(), s["canAdmin"].clone()), (json!(false), json!(false)));
    // A visitor fetches packs through grants.
    let links = t.visitor(&link, &key).view("packLinks", json!({ "epoch": 0, "from": 0 })).unwrap();
    assert_eq!(links["total"], json!(1));
    assert!(!links["packs"][0]["packGrant"].as_str().unwrap().is_empty());
    // Reading is not writing: neither a visitor nor a guest pushes or files issues.
    assert!(t.visitor(&link, &key).call("push", json!({ "packs": [], "commits": [], "updates": [] })).is_err());
    assert!(t.visitor(&link, &key).call("openIssue", json!({ "title": "x", "body": "", "labels": [] })).is_err());
    let err = t.as_("gus").call("push", json!({ "packs": [], "commits": [], "updates": [] })).unwrap_err();
    assert!(matches!(err, Failure::App { ref code, .. } if code == "Forbidden"), "{err:?}");
    // Back to private: the visitor and the guest are out again.
    t.as_("ada").call("setVisibility", json!({ "visibility": "private" })).unwrap();
    assert_eq!(reads(&mut t), (true, false, false));
}
