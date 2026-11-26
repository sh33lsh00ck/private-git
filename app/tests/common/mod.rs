//! This crate as a `calimero:app` component, and helpers the tests share.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use calimero_app_build::build_component;
use calimero_sdk::testing::{Org, TestApp};
use serde_json::{json, Value};

pub const T0: u64 = 1_700_000_000_000;

pub fn component() -> &'static [u8] {
    static BUILT: OnceLock<Vec<u8>> = OnceLock::new();
    BUILT.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let target = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("..");
        build_component(dir, &target)
            .unwrap_or_else(|e| panic!("build git-repo: {e}"))
            .component
    })
}

/// The repo in an org: `owner` (owner), `ada` (admin), `bob` and `cy` (members), `gus` (guest).
pub fn repo() -> TestApp {
    TestApp::new(
        component(),
        Org::new().admins(["ada"]).members(["bob", "cy"]).guests(["gus"]),
        T0,
    )
}

/// A fake 40-hex object id from a small number.
pub fn oid(n: u32) -> String {
    format!("{n:040x}")
}

pub fn commit(n: u32, parents: &[u32], time: u64) -> Value {
    json!({
        "oid": oid(n),
        "parents": parents.iter().map(|p| oid(*p)).collect::<Vec<_>>(),
        "author": "Ada", "email": "ada@example.com",
        "time": time.to_string(),
        "subject": format!("commit {n}"),
    })
}

/// Uploads a pack and its index (distinct bytes per `n`) and returns the `PackIn` JSON.
pub fn pack(t: &mut TestApp, n: u32) -> Value {
    let pack = t.upload_blob(format!("PACK{n}").as_bytes(), "application/x-git-packfile");
    let idx = t.upload_blob(format!("IDX{n}").as_bytes(), "application/x-git-index");
    json!({ "pack": pack, "idx": idx })
}

pub fn update(name: &str, old: Option<u32>, new: Option<u32>, force: bool) -> Value {
    json!({ "name": name, "old": old.map(oid), "new": new.map(oid), "force": force })
}
