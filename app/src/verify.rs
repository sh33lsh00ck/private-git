//! Checking a push's packs without trusting the pusher: the code a compute run executes on a
//! job node (design doc, section 11), and the devserver's stand-in verifier.
//!
//! Given the packs of a push and the repository's object index (every object id verified so
//! far), it:
//!
//! * parses every object, resolves deltas (a thin pack is refused), and recomputes each id;
//! * checks the pack's trailing checksum;
//! * checks connectivity: everything a new commit, tree or tag refers to is in the new packs
//!   or in the index, and so is every new ref tip. By induction the repository stays
//!   complete, without reading the old packs;
//! * applies policy: no object larger than `max_object_bytes`;
//! * reads the commits (parents, author, time, subject) from the objects themselves, so the
//!   app's commit index no longer comes from the client;
//! * returns the new index: the old one plus the new ids, sorted.
//!
//! Pure Rust with no SDK, so the same code runs in a compute component, natively in the
//! devserver, and in unit tests.

use std::collections::{BTreeSet, HashMap};

use miniz_oxide::inflate::core::{decompress, inflate_flags, DecompressorOxide};
use miniz_oxide::inflate::TINFLStatus;
use sha1::Digest as _;

/// The object format: SHA-1 (20-byte ids) or SHA-256 (32-byte ids).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Sha1,
    Sha256,
}

impl Format {
    pub fn id_len(self) -> usize {
        match self {
            Format::Sha1 => 20,
            Format::Sha256 => 32,
        }
    }

    fn hash(self, parts: &[&[u8]]) -> Vec<u8> {
        match self {
            Format::Sha1 => {
                let mut h = sha1::Sha1::new();
                for p in parts {
                    h.update(p);
                }
                h.finalize().to_vec()
            }
            Format::Sha256 => {
                let mut h = sha2::Sha256::new();
                for p in parts {
                    h.update(p);
                }
                h.finalize().to_vec()
            }
        }
    }
}

/// A commit as the app's index keeps it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CommitInfo {
    pub oid: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    pub time: u64,
    pub subject: String,
}

#[derive(Debug)]
pub struct Verified {
    pub commits: Vec<CommitInfo>,
    pub new_index: Vec<u8>,
    pub objects: usize,
}

const COMMIT: u8 = 1;
const TREE: u8 = 2;
const BLOB: u8 = 3;
const TAG: u8 = 4;
const OFS_DELTA: u8 = 6;
const REF_DELTA: u8 = 7;

fn type_name(t: u8) -> &'static str {
    match t {
        COMMIT => "commit",
        TREE => "tree",
        BLOB => "blob",
        _ => "tag",
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// Inflates a zlib stream whose output is `size` bytes; returns it and the input consumed.
fn inflate(input: &[u8], size: usize) -> Result<(Vec<u8>, usize), String> {
    let mut out = vec![0u8; size.max(1)];
    let mut d = DecompressorOxide::new();
    let flags = inflate_flags::TINFL_FLAG_PARSE_ZLIB_HEADER | inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
    let (status, consumed, written) = decompress(&mut d, input, &mut out, 0, flags);
    if status != TINFLStatus::Done || written != size {
        return Err(format!("corrupt zlib stream ({status:?}, {written} of {size} bytes)"));
    }
    out.truncate(size);
    Ok((out, consumed))
}

fn apply_delta(base: &[u8], delta: &[u8]) -> Result<Vec<u8>, String> {
    let bad = || "corrupt delta".to_owned();
    let mut p = 0;
    let varint = |p: &mut usize| -> Result<usize, String> {
        let (mut r, mut s) = (0usize, 0);
        loop {
            let c = *delta.get(*p).ok_or_else(bad)?;
            *p += 1;
            r |= usize::from(c & 0x7f).checked_shl(s).ok_or_else(bad)?;
            s += 7;
            if c & 0x80 == 0 {
                return Ok(r);
            }
        }
    };
    if varint(&mut p)? != base.len() {
        return Err("delta base size mismatch".into());
    }
    let size = varint(&mut p)?;
    let mut out = Vec::with_capacity(size);
    while p < delta.len() {
        let op = delta[p];
        p += 1;
        if op & 0x80 != 0 {
            let (mut off, mut len) = (0usize, 0usize);
            for (i, bit) in [0x01u8, 0x02, 0x04, 0x08].iter().enumerate() {
                if op & bit != 0 {
                    off |= usize::from(*delta.get(p).ok_or_else(bad)?) << (8 * i);
                    p += 1;
                }
            }
            for (i, bit) in [0x10u8, 0x20, 0x40].iter().enumerate() {
                if op & bit != 0 {
                    len |= usize::from(*delta.get(p).ok_or_else(bad)?) << (8 * i);
                    p += 1;
                }
            }
            if len == 0 {
                len = 0x10000;
            }
            out.extend_from_slice(base.get(off..off.checked_add(len).ok_or_else(bad)?).ok_or_else(bad)?);
        } else if op != 0 {
            let n = usize::from(op);
            out.extend_from_slice(delta.get(p..p + n).ok_or_else(bad)?);
            p += n;
        } else {
            return Err(bad());
        }
    }
    if out.len() != size {
        return Err("delta result size mismatch".into());
    }
    Ok(out)
}

/// Every object of a pack, deltas resolved: (id, type, contents).
/// One object of a pack: its id, type and contents.
pub type Object = (Vec<u8>, u8, Vec<u8>);

pub fn parse_pack(pack: &[u8], format: Format) -> Result<Vec<Object>, String> {
    let hl = format.id_len();
    if pack.len() < 12 + hl || &pack[..4] != b"PACK" {
        return Err("not a packfile".into());
    }
    let version = u32::from_be_bytes([pack[4], pack[5], pack[6], pack[7]]);
    if version != 2 && version != 3 {
        return Err(format!("unsupported pack version {version}"));
    }
    let end = pack.len() - hl;
    if format.hash(&[&pack[..end]]) != pack[end..] {
        return Err("pack checksum does not match".into());
    }
    let count = u32::from_be_bytes([pack[8], pack[9], pack[10], pack[11]]) as usize;
    let mut at_offset: HashMap<usize, usize> = HashMap::new();
    let mut by_id: HashMap<Vec<u8>, usize> = HashMap::new();
    let mut out: Vec<Object> = Vec::with_capacity(count);
    let mut p = 12;
    for _ in 0..count {
        let start = p;
        let byte = |p: usize| pack.get(p).copied().filter(|_| p < end).ok_or("truncated pack");
        let mut c = byte(p)?;
        p += 1;
        let t = (c >> 4) & 7;
        let mut size = usize::from(c & 15);
        let mut shift = 4;
        while c & 0x80 != 0 {
            c = byte(p)?;
            p += 1;
            size |= usize::from(c & 0x7f).checked_shl(shift).ok_or("bad object size")?;
            shift += 7;
        }
        let (kind, data) = match t {
            COMMIT | TREE | BLOB | TAG => {
                let (data, used) = inflate(&pack[p..end], size)?;
                p += used;
                (t, data)
            }
            OFS_DELTA => {
                c = byte(p)?;
                p += 1;
                let mut ofs = usize::from(c & 0x7f);
                while c & 0x80 != 0 {
                    c = byte(p)?;
                    p += 1;
                    ofs = ((ofs + 1) << 7) + usize::from(c & 0x7f);
                }
                let base_at = start.checked_sub(ofs).ok_or("bad delta offset")?;
                let &bi = at_offset.get(&base_at).ok_or("delta base is not an object of this pack")?;
                let (delta, used) = inflate(&pack[p..end], size)?;
                p += used;
                (out[bi].1, apply_delta(&out[bi].2, &delta)?)
            }
            REF_DELTA => {
                let base = pack.get(p..p + hl).ok_or("truncated pack")?.to_vec();
                p += hl;
                let &bi = by_id.get(&base).ok_or("thin pack: a delta base is not in the pack")?;
                let (delta, used) = inflate(&pack[p..end], size)?;
                p += used;
                (out[bi].1, apply_delta(&out[bi].2, &delta)?)
            }
            _ => return Err(format!("unknown object type {t}")),
        };
        let id = format.hash(&[format!("{} {}\0", type_name(kind), data.len()).as_bytes(), &data]);
        let _ = at_offset.insert(start, out.len());
        let _ = by_id.insert(id.clone(), out.len());
        out.push((id, kind, data));
    }
    if p != end {
        return Err("trailing bytes after the last object".into());
    }
    Ok(out)
}

/// The ids an object refers to, and for a commit its index row.
fn references(kind: u8, data: &[u8], format: Format) -> Result<(Vec<Vec<u8>>, Option<CommitInfo>), String> {
    let hl = format.id_len();
    let id_of = |s: &str| unhex(s).filter(|v| v.len() == hl).ok_or_else(|| format!("bad object id {s:?}"));
    match kind {
        COMMIT | TAG => {
            let text = String::from_utf8_lossy(data);
            let (head, message) = text.split_once("\n\n").unwrap_or((&text, ""));
            let mut refs = Vec::new();
            let (mut parents, mut author) = (Vec::new(), None);
            for line in head.lines() {
                if let Some(v) = line.strip_prefix("tree ").filter(|_| kind == COMMIT) {
                    refs.push(id_of(v)?);
                } else if let Some(v) = line.strip_prefix("parent ").filter(|_| kind == COMMIT) {
                    refs.push(id_of(v)?);
                    parents.push(v.to_owned());
                } else if let Some(v) = line.strip_prefix("object ").filter(|_| kind == TAG) {
                    refs.push(id_of(v)?);
                } else if let Some(v) = line.strip_prefix("author ") {
                    author = Some(v.to_owned());
                }
            }
            if refs.is_empty() {
                return Err(format!("a {} without its {}", type_name(kind), if kind == COMMIT { "tree" } else { "object" }));
            }
            let info = (kind == COMMIT).then(|| {
                let a = author.unwrap_or_default();
                let (name, rest) = a.split_once(" <").unwrap_or((&a, ""));
                let (email, when) = rest.split_once("> ").unwrap_or((rest, ""));
                CommitInfo {
                    oid: String::new(),
                    parents,
                    author: name.to_owned(),
                    email: email.to_owned(),
                    time: when.split(' ').next().and_then(|t| t.parse().ok()).unwrap_or(0),
                    subject: message.lines().next().unwrap_or("").chars().take(200).collect(),
                }
            });
            Ok((refs, info))
        }
        TREE => {
            let mut refs = Vec::new();
            let mut p = 0;
            while p < data.len() {
                let sp = data[p..].iter().position(|&b| b == b' ').ok_or("corrupt tree")? + p;
                let nul = data[sp..].iter().position(|&b| b == 0).ok_or("corrupt tree")? + sp;
                let id = data.get(nul + 1..nul + 1 + hl).ok_or("corrupt tree")?;
                // A submodule (mode 160000) points into another repository.
                if &data[p..sp] != b"160000" {
                    refs.push(id.to_vec());
                }
                p = nul + 1 + hl;
            }
            Ok((refs, None))
        }
        _ => Ok((Vec::new(), None)),
    }
}

/// Checks a push. `index` is the concatenation of every id verified so far, sorted.
pub fn verify(packs: &[Vec<u8>], index: &[u8], tips: &[String], max_object_bytes: u64, format: Format) -> Result<Verified, String> {
    let hl = format.id_len();
    if !index.len().is_multiple_of(hl) {
        return Err("corrupt object index".into());
    }
    let old: Vec<&[u8]> = index.chunks(hl).collect();
    let in_old = |id: &[u8]| old.binary_search(&id).is_ok();
    let mut objects = Vec::new();
    for (i, pack) in packs.iter().enumerate() {
        objects.extend(parse_pack(pack, format).map_err(|e| format!("pack {}: {e}", i + 1))?);
    }
    let new: BTreeSet<Vec<u8>> = objects.iter().map(|(id, _, _)| id.clone()).collect();
    let known = |id: &[u8]| new.contains(id) || in_old(id);
    let mut commits = Vec::new();
    for (id, kind, data) in &objects {
        if *kind == BLOB && data.len() as u64 > max_object_bytes {
            return Err(format!("blob {} is {} bytes; the limit is {max_object_bytes}", hex(id), data.len()));
        }
        let (refs, info) = references(*kind, data, format).map_err(|e| format!("{} {}: {e}", type_name(*kind), hex(id)))?;
        if let Some(missing) = refs.iter().find(|r| !known(r)) {
            return Err(format!("{} {} refers to {}, which is neither in the push nor in the repository", type_name(*kind), hex(id), hex(missing)));
        }
        if let Some(mut info) = info {
            info.oid = hex(id);
            commits.push(info);
        }
    }
    for tip in tips {
        let id = unhex(tip).filter(|v| v.len() == hl).ok_or_else(|| format!("bad tip {tip:?}"))?;
        if !known(&id) {
            return Err(format!("ref target {tip} is neither in the push nor in the repository"));
        }
    }
    commits.sort_by(|a, b| a.oid.cmp(&b.oid));
    commits.dedup_by(|a, b| a.oid == b.oid);
    let mut all: BTreeSet<&[u8]> = old.iter().copied().collect();
    all.extend(new.iter().map(Vec::as_slice));
    Ok(Verified { commits, new_index: all.into_iter().flatten().copied().collect(), objects: new.len() })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[allow(clippy::cloned_ref_to_slice_refs, reason = "test literals read better")]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use super::*;

    fn git(dir: &Path, args: &[&str], input: Option<&str>) -> Vec<u8> {
        use std::io::Write as _;
        let mut c = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Ada")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .env("GIT_AUTHOR_DATE", "@1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "@1700000000 +0000")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("git");
        if let Some(i) = input {
            c.stdin.as_mut().unwrap().write_all(i.as_bytes()).unwrap();
        }
        let out = c.wait_with_output().unwrap();
        assert!(out.status.success(), "git {args:?}");
        out.stdout
    }

    fn rev(dir: &Path, r: &str) -> String {
        String::from_utf8(git(dir, &["rev-parse", r], None)).unwrap().trim().to_owned()
    }

    /// A repo with two commits on main (the second with a large, delta-friendly file) and the
    /// packs: everything, and only the second commit's new objects.
    fn repo(format: &str) -> (tempfile::TempDir, Vec<u8>, Vec<u8>) {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        git(d, &["init", "-q", "-b", "main", &format!("--object-format={format}")], None);
        let text: String = (0..400).map(|i| format!("line {i} of a file that deltas well\n")).collect();
        std::fs::write(d.join("a.txt"), &text).unwrap();
        git(d, &["add", "-A"], None);
        git(d, &["commit", "-qm", "First"], None);
        std::fs::write(d.join("a.txt"), format!("{text}one more line\n")).unwrap();
        std::fs::create_dir(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/b.txt"), "b\n").unwrap();
        git(d, &["add", "-A"], None);
        git(d, &["commit", "-qm", "Second\n\nbody"], None);
        let all = git(d, &["pack-objects", "--revs", "--stdout", "-q"], Some("main\n"));
        let first = rev(d, "main~1");
        let second = git(d, &["pack-objects", "--revs", "--stdout", "-q"], Some(&format!("main\n^{first}\n")));
        (dir, all, second)
    }

    #[test]
    fn a_full_pack_verifies_and_yields_its_commits_and_index() {
        for (name, f) in [("sha1", Format::Sha1), ("sha256", Format::Sha256)] {
            let (dir, all, _) = repo(name);
            let tip = rev(dir.path(), "main");
            let v = verify(&[all], &[], &[tip.clone()], 1 << 20, f).unwrap();
            assert_eq!(v.commits.len(), 2, "{name}");
            let second = v.commits.iter().find(|c| c.oid == tip).unwrap();
            assert_eq!((second.subject.as_str(), second.author.as_str(), second.time), ("Second", "Ada", 1_700_000_000));
            assert_eq!(second.parents, [rev(dir.path(), "main~1")]);
            // git agrees on the object count.
            let count = String::from_utf8(git(dir.path(), &["rev-list", "--objects", "--count", "main"], None)).unwrap();
            assert_eq!(v.objects.to_string(), count.trim(), "{name}");
            assert_eq!(v.new_index.len(), v.objects * f.id_len());
        }
    }

    #[test]
    fn an_incremental_pack_needs_the_index() {
        let (dir, all, second) = repo("sha1");
        let tip = rev(dir.path(), "main");
        let err = verify(&[second.clone()], &[], &[tip.clone()], 1 << 20, Format::Sha1).unwrap_err();
        assert!(err.contains("neither in the push nor in the repository"), "{err}");
        let first_tip = rev(dir.path(), "main~1");
        let base = git(dir.path(), &["pack-objects", "--revs", "--stdout", "-q"], Some(&format!("{first_tip}\n")));
        let index = verify(&[base], &[], &[first_tip], 1 << 20, Format::Sha1).unwrap().new_index;
        let v = verify(&[second], &index, &[tip], 1 << 20, Format::Sha1).unwrap();
        assert_eq!(v.commits.len(), 1);
        assert_eq!(v.new_index, verify(&[all], &[], &[], 1 << 20, Format::Sha1).unwrap().new_index);
    }

    #[test]
    fn tampering_policy_and_dangling_tips_are_refused() {
        let (dir, all, _) = repo("sha1");
        let tip = rev(dir.path(), "main");
        let mut bad = all.clone();
        let mid = bad.len() / 2;
        bad[mid] ^= 0x40;
        assert!(verify(&[bad], &[], &[], 1 << 20, Format::Sha1).unwrap_err().contains("checksum"));
        assert!(verify(&[all.clone()], &[], &[], 100, Format::Sha1).unwrap_err().contains("the limit is 100"));
        let ghost = "ab".repeat(20);
        assert!(verify(&[all], &[], &[tip, ghost], 1 << 20, Format::Sha1).unwrap_err().contains("ref target"));
    }

    #[test]
    fn a_thin_pack_is_refused() {
        let (dir, _, _) = repo("sha1");
        let first = rev(dir.path(), "main~1");
        let thin = git(dir.path(), &["pack-objects", "--revs", "--stdout", "--thin", "-q"], Some(&format!("main\n^{first}\n")));
        let err = verify(&[thin], &[], &[], 1 << 20, Format::Sha1).unwrap_err();
        assert!(err.contains("thin pack") || err.contains("neither"), "{err}");
    }
}
