//! A one-process stand-in for a Calimero cluster, for developing the git-repo app, the
//! remote helper and the web UI without a cluster.
//!
//! It runs the real `git-repo` component on the SDK's test harness (`calimero_sdk::testing`,
//! the same wasmtime engine a node uses) and serves the node's routes the prototype needs, with
//! the node's request and answer shapes:
//!
//! * `POST /apps/{app}/intents` `{method, args}` and `POST /apps/{app}/views`;
//! * `POST /apps/{app}/blobs` (raw bytes) and `GET /apps/{app}/blobs/{id}`;
//! * `GET /apps/{app}/events`, a server-sent event stream of the app's events.
//!
//! What it is not: no attestation, no sealed channel, no replication, no passkeys. A caller
//! names its account in `Authorization: Bearer <account>`. Never expose it beyond loopback.
//!
//! State survives restarts: every call and upload is appended to `<data>/<repo>/journal.jsonl`
//! and replayed on start; blob bytes live in `<data>/<repo>/blobs/`.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use calimero_sdk::testing::{Failure, Org, TestApp};
use calimero_sdk::BlobRef;
use git_repo::verify;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const MAX_BLOB_BYTES: usize = 47 * 1024 * 1024;

struct Config {
    listen: String,
    data: PathBuf,
    web: PathBuf,
    repos: Vec<String>,
    admins: Vec<String>,
    members: Vec<String>,
    guests: Vec<String>,
    component: Option<PathBuf>,
    verify: bool,
}

fn usage() -> ! {
    eprintln!(
        "usage: devserver [--listen 127.0.0.1:7878] [--data .devserver] [--web ../web]\n\
         \x20                [--repo NAME]... [--admins a,b] [--members c,d] [--guests e] [--component git_repo.wasm] [--verify]\n\
         \n\
         Accounts: `owner` always; --admins and --members add more. Callers name theirs in\n\
         `Authorization: Bearer <account>`. Without --component the app in ../app is built.\n\
         --verify turns push verification on (mode `external`) in repos that have no history yet;\n\
         the devserver then checks every proposed push itself, as a compute run would."
    );
    std::process::exit(2)
}

fn parse_args() -> Config {
    let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut c = Config {
        listen: "127.0.0.1:7878".into(),
        data: PathBuf::from(".devserver"),
        web: here.join("../web"),
        repos: Vec::new(),
        admins: vec!["ada".into()],
        members: vec!["bob".into(), "cy".into()],
        guests: vec!["gus".into()],
        component: None,
        verify: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().unwrap_or_else(|| usage());
        let list = |s: String| s.split(',').filter(|x| !x.is_empty()).map(str::to_owned).collect();
        match a.as_str() {
            "--listen" => c.listen = val(),
            "--data" => c.data = PathBuf::from(val()),
            "--web" => c.web = PathBuf::from(val()),
            "--repo" => c.repos.push(val()),
            "--admins" => c.admins = list(val()),
            "--members" => c.members = list(val()),
            "--guests" => c.guests = list(val()),
            "--component" => c.component = Some(PathBuf::from(val())),
            "--verify" => c.verify = true,
            _ => usage(),
        }
    }
    if c.repos.is_empty() {
        c.repos.push("demo".into());
    }
    c
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ------------------------------------------------------------------------------- the apps

enum Op {
    Run { repo: String, account: String, method: String, args: Value, view: bool, reply: Sender<Result<(u64, Value), (u16, Value)>> },
    Upload { repo: String, bytes: Vec<u8>, mime: String, reply: Sender<Result<(u64, String), (u16, Value)>> },
    UploadFile { repo: String, account: String, bytes: Vec<u8>, reply: Sender<Result<(u64, String), (u16, Value)>> },
    Blob { repo: String, id: String, reply: Sender<Option<(Vec<u8>, String)>> },
    Events { repo: String, account: String, from: usize, reply: Sender<Vec<(String, Value)>> },
    Repos { reply: Sender<Vec<String>> },
    CreateLink { repo: String, account: String, reply: Sender<Result<(String, String), (u16, Value)>> },
    Links { repo: String, reply: Sender<Vec<String>> },
    CreateRepo { name: String, reply: Sender<Result<(), String>> },
    Accounts { reply: Sender<Vec<(String, String)>> },
}

struct Repo {
    app: TestApp,
    dir: PathBuf,
    index: u64,
    mimes: HashMap<String, String>,
    /// The public links' keys (the node logs only these, never a token).
    links: std::collections::HashSet<String>,
}

impl Repo {
    fn journal(&self, entry: &Value) {
        let mut f = OpenOptions::new().create(true).append(true).open(self.dir.join("journal.jsonl")).expect("journal");
        writeln!(f, "{entry}").expect("journal write");
    }

    /// Stores a sealed file (here: plaintext on disk) as `uploader` ("" for a run's output).
    fn add_file(&mut self, bytes: &[u8], uploader: &str, now: u64) -> String {
        let id = if uploader.is_empty() { self.app.add_file(bytes) } else { self.app.add_file_by(bytes, uploader) }.id();
        let path = self.dir.join("blobs").join(&id);
        if !path.exists() {
            fs::write(&path, bytes).expect("file write");
        }
        self.index += 1;
        self.journal(&json!({ "t": "file", "id": id, "as": uploader, "now": now }));
        id
    }

    /// Plays the platform's external verifier (mode `external`): every operation the app
    /// lists as waiting is checked with the same code a compute run executes, and the verdict
    /// is delivered as the system.
    fn verify_pending(&mut self) {
        let mode = self.app.as_("owner").view("settings", json!({})).ok().and_then(|s| s["verification"].as_str().map(str::to_owned));
        if mode.as_deref() != Some("external") {
            return;
        }
        let Ok(work) = self.app.as_("owner").view("pendingWork", json!({})) else { return };
        for w in work.as_array().cloned().unwrap_or_default() {
            let read = |r: &Repo, id: &str| BlobRef::parse(id).and_then(|b| r.app.file(&b)).unwrap_or_default();
            let packs: Vec<Vec<u8>> = w["files"].as_array().cloned().unwrap_or_default().iter().map(|f| read(self, f.as_str().unwrap_or(""))).collect();
            let index = w["index"].as_str().map(|i| read(self, i)).unwrap_or_default();
            let tips: Vec<String> = w["tips"].as_array().cloned().unwrap_or_default().iter().filter_map(|t| t.as_str().map(str::to_owned)).collect();
            let max: u64 = w["maxObjectBytes"].as_str().and_then(|m| m.parse().ok()).unwrap_or(45 << 20);
            let format = if w["sha256"].as_bool() == Some(true) { verify::Format::Sha256 } else { verify::Format::Sha1 };
            let now = now_ms();
            self.app.set_time(now);
            let (verdict, index) = match verify::verify(&packs, &index, &tips, max, format) {
                Ok(v) => {
                    let commits: Vec<Value> = v.commits.iter().map(|c| json!({
                        "oid": c.oid, "parents": c.parents, "author": c.author, "email": c.email,
                        "time": c.time.to_string(), "subject": c.subject,
                    })).collect();
                    let id = self.add_file(&v.new_index, "", now);
                    (json!({ "op": w["id"], "ok": true, "reason": "", "commits": commits, "objects": v.objects }), json!(id))
                }
                Err(reason) => (json!({ "op": w["id"], "ok": false, "reason": reason, "commits": [], "objects": 0 }), Value::Null),
            };
            let args = json!({ "verdict": verdict, "index": index });
            match self.app.system().call("deliverVerdict", args.clone()) {
                Ok(_) => {
                    self.index += 1;
                    self.journal(&json!({ "t": "call", "as": SYSTEM, "method": "deliverVerdict", "args": args, "now": now }));
                    eprintln!("verified operation {}: {}", w["id"], if verdict["ok"] == json!(true) { "passed".to_owned() } else { format!("refused: {}", verdict["reason"]) });
                }
                Err(e) => eprintln!("delivering a verdict failed: {e:?}"),
            }
        }
    }
}

/// The journal's name for the platform as caller.
const SYSTEM: &str = "__system__";

fn failure(f: Failure) -> (u16, Value) {
    match f {
        Failure::App { code, fields } => (
            422,
            json!({ "status": 422, "error": "APP_ERROR", "message": format!("{code}: {fields}"),
                    "details": { "code": code, "fields": fields } }),
        ),
        Failure::Refused { status, code } => (status, json!({ "status": status, "error": code, "message": code })),
        Failure::Trap(kind) => (422, json!({ "status": 422, "error": "TRAP", "message": format!("{kind:?}") })),
        Failure::ConfirmRequired => (412, json!({ "status": 412, "error": "CONFIRM_REQUIRED", "message": "confirm" })),
        Failure::BadOutput(m) => (500, json!({ "status": 500, "error": "BAD_OUTPUT", "message": m })),
    }
}

fn apps_thread(cfg_data: PathBuf, repos: Vec<String>, org: Org, accounts: Vec<(String, String)>, component: Vec<u8>, verify_new: bool, rx: Receiver<Op>) {
    let open = |name: &str| -> Repo {
        let name = name.to_owned();
        let dir = cfg_data.join(&name);
        fs::create_dir_all(dir.join("blobs")).expect("data dir");
        let mut repo = Repo { app: TestApp::new(&component, org.clone(), now_ms()), dir, index: 0, mimes: HashMap::new(), links: std::collections::HashSet::new() };
        let journal = repo.dir.join("journal.jsonl");
        if let Ok(f) = fs::File::open(&journal) {
            let mut replayed = 0;
            for line in BufReader::new(f).lines().map_while(Result::ok) {
                let Ok(e) = serde_json::from_str::<Value>(&line) else { continue };
                repo.app.set_time(e["now"].as_u64().unwrap_or(0));
                match e["t"].as_str() {
                    Some("blob") => {
                        let id = e["id"].as_str().unwrap_or_default().to_owned();
                        if let Ok(bytes) = fs::read(repo.dir.join("blobs").join(&id)) {
                            let mime = e["mime"].as_str().unwrap_or("application/octet-stream").to_owned();
                            let _ = repo.app.upload_blob(&bytes, &mime);
                            let _ = repo.mimes.insert(id, mime);
                        }
                    }
                    Some("file") => {
                        let id = e["id"].as_str().unwrap_or_default();
                        if let Ok(bytes) = fs::read(repo.dir.join("blobs").join(id)) {
                            match e["as"].as_str().unwrap_or("") {
                                "" => drop(repo.app.add_file(&bytes)),
                                who => drop(repo.app.add_file_by(&bytes, who)),
                            }
                        }
                    }
                    Some("link") => {
                        let _ = repo.links.insert(e["link"].as_str().unwrap_or_default().to_owned());
                    }
                    Some("call") => {
                        let (method, args) = (e["method"].as_str().unwrap_or(""), e["args"].clone());
                        let who = e["as"].as_str().unwrap_or("owner");
                        let _ = match (who, visitor_parts(who)) {
                            (SYSTEM, _) => repo.app.system().call(method, args),
                            (_, Some((link, key))) => repo.app.visitor(link, key).call(method, args),
                            (who, None) => repo.app.as_(who).call(method, args),
                        };
                    }
                    _ => {}
                }
                repo.index += 1;
                replayed += 1;
            }
            eprintln!("repo {name}: replayed {replayed} journal entries");
        } else if verify_new {
            let now = now_ms();
            let args = json!({ "mode": "external", "maxObjectBytes": null });
            if repo.app.as_("owner").call("setVerification", args.clone()).is_ok() {
                repo.index += 1;
                repo.journal(&json!({ "t": "call", "as": "owner", "method": "setVerification", "args": args, "now": now }));
            }
        }
        repo
    };
    let mut apps: HashMap<String, Repo> = HashMap::new();
    // The repos named on the command line, and every repo created at runtime before.
    let mut names = repos;
    if let Ok(dirs) = fs::read_dir(&cfg_data) {
        for d in dirs.flatten() {
            if d.path().join("journal.jsonl").is_file() {
                names.push(d.file_name().to_string_lossy().into_owned());
            }
        }
    }
    names.sort();
    names.dedup();
    for name in names {
        let repo = open(&name);
        let _ = apps.insert(name, repo);
    }
    let missing = || (404, json!({ "status": 404, "error": "NOT_FOUND", "message": "no such app" }));

    for op in rx {
        match op {
            Op::Run { repo, account, method, args, view, reply } => {
                let Some(r) = apps.get_mut(&repo) else { let _ = reply.send(Err(missing())); continue };
                let now = now_ms();
                r.app.set_time(now);
                let visitor = visitor_parts(&account).map(|(l, k)| (l.to_owned(), k.to_owned()));
                if let Some((link, _)) = &visitor {
                    if !r.links.contains(link) {
                        let _ = reply.send(Err((401, json!({ "status": 401, "error": "UNAUTHENTICATED", "message": "no such public link" }))));
                        continue;
                    }
                }
                let out = if view {
                    match &visitor {
                        Some((l, k)) => r.app.visitor(l, k).view(&method, args),
                        None => r.app.as_(&account).view(&method, args),
                    }
                    .map(|v| (r.index, v))
                    .map_err(failure)
                } else {
                    let ran = match &visitor {
                        Some((l, k)) => r.app.visitor(l, k).call(&method, args.clone()),
                        None => r.app.as_(&account).call(&method, args.clone()),
                    };
                    match ran {
                        Ok(v) => {
                            r.index += 1;
                            r.journal(&json!({ "t": "call", "as": account, "method": method, "args": args, "now": now }));
                            let index = r.index;
                            r.verify_pending();
                            Ok((index, v))
                        }
                        Err(f) => Err(failure(f)),
                    }
                };
                let _ = reply.send(out);
            }
            Op::Upload { repo, bytes, mime, reply } => {
                let Some(r) = apps.get_mut(&repo) else { let _ = reply.send(Err(missing())); continue };
                let id = hex(&Sha256::digest(&bytes));
                let path = r.dir.join("blobs").join(&id);
                if !path.exists() {
                    fs::write(&path, &bytes).expect("blob write");
                }
                let now = now_ms();
                r.app.set_time(now);
                let _ = r.app.upload_blob(&bytes, &mime);
                let _ = r.mimes.insert(id.clone(), mime.clone());
                r.index += 1;
                r.journal(&json!({ "t": "blob", "id": id, "mime": mime, "now": now }));
                let _ = reply.send(Ok((r.index, id)));
            }
            Op::UploadFile { repo, account, bytes, reply } => {
                let Some(r) = apps.get_mut(&repo) else { let _ = reply.send(Err(missing())); continue };
                let now = now_ms();
                r.app.set_time(now);
                let id = r.add_file(&bytes, &account, now);
                let _ = reply.send(Ok((r.index, id)));
            }
            Op::Blob { repo, id, reply } => {
                let found = apps.get(&repo).and_then(|r| {
                    let mime = r.mimes.get(&id)?.clone();
                    fs::read(r.dir.join("blobs").join(&id)).ok().map(|b| (b, mime))
                });
                let _ = reply.send(found);
            }
            Op::CreateLink { repo, account, reply } => {
                let Some(r) = apps.get_mut(&repo) else { let _ = reply.send(Err(missing())); continue };
                // As on a node: whoever may change the instance's access (here: the owner and admins).
                let manager = accounts.iter().any(|(a, role)| a == &account && (role == "owner" || role == "admin"));
                if !manager {
                    let _ = reply.send(Err((403, json!({ "status": 403, "error": "FORBIDDEN", "message": "only the owner or an admin makes public links" }))));
                    continue;
                }
                let token = new_token();
                let link = public_link_key(&token);
                let _ = r.links.insert(link.clone());
                r.index += 1;
                r.journal(&json!({ "t": "link", "link": link, "now": now_ms() }));
                let _ = reply.send(Ok((link, token)));
            }
            Op::Links { repo, reply } => {
                let mut links: Vec<String> = apps.get(&repo).map(|r| r.links.iter().cloned().collect()).unwrap_or_default();
                links.sort();
                let _ = reply.send(links);
            }
            Op::Events { repo, account, from, reply } => {
                let events = if visitor_parts(&account).is_some() { Vec::new() } else { apps.get(&repo).map(|r| r.app.events_for(&account)).unwrap_or_default() };
                let _ = reply.send(events.into_iter().skip(from).collect());
            }
            Op::Repos { reply } => {
                let mut names: Vec<_> = apps.keys().cloned().collect();
                names.sort();
                let _ = reply.send(names);
            }
            Op::CreateRepo { name, reply } => {
                let ok = !name.is_empty()
                    && name.len() <= 64
                    && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_' || b == b'.')
                    && !name.starts_with('.');
                let out = if !ok {
                    Err("a repository name is 1 to 64 of a-z, 0-9, '-', '_' and '.'".to_owned())
                } else if let std::collections::hash_map::Entry::Vacant(slot) = apps.entry(name.clone()) {
                    let repo = open(&name);
                    // A repo with no journal entry yet would not be found again after a restart.
                    if !repo.dir.join("journal.jsonl").exists() {
                        repo.journal(&json!({ "t": "created", "now": now_ms() }));
                    }
                    let _ = slot.insert(repo);
                    Ok(())
                } else {
                    Err(format!("{name} exists"))
                };
                let _ = reply.send(out);
            }
            Op::Accounts { reply } => {
                let _ = reply.send(accounts.clone());
            }
        }
    }
}

// ------------------------------------------------------------------------------- HTTP
//
// A minimal HTTP/1.1 server on the standard library: one thread per connection, one request
// per connection (`Connection: close`). Enough for a local dev server, and it lets the event
// stream flush each event as it happens.

struct HttpRequest {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn new(status: u16, content_type: &str, body: Vec<u8>) -> Self {
        Self { status, headers: vec![("Content-Type".into(), content_type.into())], body }
    }

    fn with_header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "",
    }
}

fn write_head(out: &mut TcpStream, status: u16, headers: &[(String, String)], length: Option<usize>) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {status} {}\r\nConnection: close\r\n", reason(status));
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(n) = length {
        head.push_str(&format!("Content-Length: {n}\r\n"));
    }
    head.push_str("\r\n");
    out.write_all(head.as_bytes())
}

fn send(out: &mut TcpStream, r: HttpResponse) {
    let _ = write_head(out, r.status, &r.headers, Some(r.body.len())).and_then(|()| out.write_all(&r.body));
    let _ = out.flush();
}

/// Reads one request; `Err` with a response when it is refused before its body is read.
fn read_request(stream: &mut TcpStream) -> Result<HttpRequest, Option<HttpResponse>> {
    let mut reader = BufReader::new(stream.try_clone().map_err(|_| None)?);
    let mut line = String::new();
    if reader.read_line(&mut line).map_err(|_| None)? == 0 {
        return Err(None);
    }
    let mut parts = line.split_whitespace();
    let (Some(method), Some(url)) = (parts.next(), parts.next()) else {
        return Err(Some(error(400, "BAD_REQUEST", "bad request line")));
    };
    let (method, url) = (method.to_owned(), url.to_owned());
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).map_err(|_| None)? == 0 {
            break;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
        if headers.len() > 100 {
            return Err(Some(error(400, "BAD_REQUEST", "too many headers")));
        }
    }
    let req = HttpRequest { method, url, headers, body: Vec::new() };
    let length: usize = req.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if length > MAX_BLOB_BYTES {
        return Err(Some(error(413, "TOO_LARGE", "a blob is at most 47 MiB")));
    }
    if req.header("Expect").is_some_and(|v| v.eq_ignore_ascii_case("100-continue")) {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).map_err(|_| None)?;
    Ok(HttpRequest { body, ..req })
}

fn json_response(status: u16, body: &Value) -> HttpResponse {
    HttpResponse::new(status, "application/json", body.to_string().into_bytes())
}

fn error(status: u16, code: &str, message: &str) -> HttpResponse {
    json_response(status, &json!({ "status": status, "error": code, "message": message }))
}

fn account_of(req: &HttpRequest) -> Option<String> {
    let header = req
        .header("Authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    // EventSource cannot send headers: the event stream also takes `?as=<account>`.
    header.or_else(|| {
        let (path, query) = req.url.split_once('?')?;
        if !path.ends_with("/events") {
            return None;
        }
        query.split('&').find_map(|kv| kv.strip_prefix("as=")).map(str::to_owned).filter(|s| !s.is_empty())
    })
}

/// A server-sent event stream: the app's events for the account, polled every 300 ms.
fn stream_events(out: &mut TcpStream, tx: &Sender<Op>, repo: String, account: String) {
    let headers = vec![
        ("Content-Type".to_owned(), "text/event-stream".to_owned()),
        ("Cache-Control".to_owned(), "no-cache".to_owned()),
    ];
    if write_head(out, 200, &headers, None).and_then(|()| out.write_all(b": stream open\n\n")).and_then(|()| out.flush()).is_err() {
        return;
    }
    // Start after what already happened: a client that opens the stream wants what comes next.
    let mut sent = {
        let (reply, rx) = mpsc::channel();
        let _ = tx.send(Op::Events { repo: repo.clone(), account: account.clone(), from: 0, reply });
        rx.recv().map(|e| e.len()).unwrap_or(0)
    };
    let mut idle = 0u32;
    loop {
        let (reply, rx) = mpsc::channel();
        if tx.send(Op::Events { repo: repo.clone(), account: account.clone(), from: sent, reply }).is_err() {
            return;
        }
        let Ok(events) = rx.recv() else { return };
        let mut buf = String::new();
        for (name, data) in events {
            sent += 1;
            buf.push_str(&format!("event: {name}\nid: {sent}\ndata: {data}\n\n"));
        }
        idle = if buf.is_empty() { idle + 1 } else { 0 };
        if idle > 0 && idle.is_multiple_of(50) {
            buf.push_str(": keep-alive\n\n");
        }
        if !buf.is_empty() && out.write_all(buf.as_bytes()).and_then(|()| out.flush()).is_err() {
            return;
        }
        thread::sleep(Duration::from_millis(300));
    }
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    }
}

fn handle(mut stream: TcpStream, tx: Sender<Op>, web: PathBuf) {
    let req = match read_request(&mut stream) {
        Ok(r) => r,
        Err(Some(resp)) => return send(&mut stream, resp),
        Err(None) => return,
    };
    let path = req.url.split('?').next().unwrap_or("").to_owned();
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();

    // The web UI.
    if req.method == "GET" && (parts.is_empty() || (parts[0] != "apps" && parts[0] != "dev")) {
        let rel = if parts.is_empty() { "index.html".to_owned() } else { parts.join("/") };
        let file = web.join(&rel);
        let file = if rel.contains("..") || !file.is_file() { web.join("index.html") } else { file };
        let resp = match fs::read(&file) {
            Ok(bytes) => HttpResponse::new(200, content_type(&file), bytes).with_header("Cache-Control", "no-cache"),
            Err(_) => error(404, "NOT_FOUND", "no web UI found"),
        };
        return send(&mut stream, resp);
    }

    if parts.first() == Some(&"dev") {
        let body = match parts.get(1) {
            Some(&"repos") if req.method == "POST" => {
                let name = serde_json::from_slice::<Value>(&req.body).ok().and_then(|v| v["name"].as_str().map(str::to_owned)).unwrap_or_default();
                let (reply, rx) = mpsc::channel();
                let _ = tx.send(Op::CreateRepo { name: name.clone(), reply });
                return send(&mut stream, match rx.recv() {
                    Ok(Ok(())) => json_response(200, &json!({ "name": name })),
                    Ok(Err(m)) => error(400, "BAD_REQUEST", &m),
                    Err(_) => error(503, "UNAVAILABLE", "server stopping"),
                });
            }
            Some(&"repos") => {
                let (reply, rx) = mpsc::channel();
                let _ = tx.send(Op::Repos { reply });
                json!({ "repos": rx.recv().unwrap_or_default() })
            }
            Some(&"accounts") => {
                let (reply, rx) = mpsc::channel();
                let _ = tx.send(Op::Accounts { reply });
                let list: Vec<Value> =
                    rx.recv().unwrap_or_default().into_iter().map(|(a, role)| json!({ "account": a, "role": role })).collect();
                json!({ "accounts": list })
            }
            _ => return send(&mut stream, error(404, "NOT_FOUND", "unknown route")),
        };
        return send(&mut stream, json_response(200, &body));
    }

    // A blob download with a grant needs no credential: the app handed the grant out.
    if req.method == "GET" && parts.len() == 4 && parts[0] == "apps" && parts[2] == "blobs" {
        if let Some(grant) = req.url.split_once('?').and_then(|(_, q)| q.split('&').find_map(|kv| kv.strip_prefix("grant="))) {
            // The harness's grants are `<id>.<expires_ms>` (a node's are HMACs): valid for this
            // blob until they expire.
            let ok = grant.split_once('.').is_some_and(|(id, exp)| id == parts[3] && exp.parse::<u64>().is_ok_and(|e| e > now_ms()));
            if !ok {
                return send(&mut stream, error(404, "NOT_FOUND", "no such blob, or the grant expired"));
            }
            let (reply, rx) = mpsc::channel();
            let _ = tx.send(Op::Blob { repo: parts[1].to_owned(), id: parts[3].to_owned(), reply });
            return send(&mut stream, match rx.recv().ok().flatten() {
                Some((bytes, mime)) => HttpResponse::new(200, &mime, bytes),
                None => error(404, "NOT_FOUND", "the app holds no such blob"),
            });
        }
    }
    let Some(account) = account_of(&req) else {
        return send(&mut stream, error(401, "UNAUTHENTICATED", "send Authorization: Bearer <account>"));
    };
    // A visitor through a public link: `Bearer vis1.<token>.<key>.<at>.<signature>`, checked as
    // a node checks it; it may only call and view (the app admits it to its public methods).
    let account = if let Some(cred) = account.strip_prefix("vis1.") {
        match check_visitor(cred) {
            Ok((link, key)) => {
                if !(parts.len() == 3 && parts[0] == "apps" && (parts[2] == "intents" || parts[2] == "views")) {
                    return send(&mut stream, error(403, "VISITOR_ONLY", "a visitor may only call an app's public methods"));
                }
                format!("vis:{link}:{key}")
            }
            Err(m) => return send(&mut stream, error(401, "UNAUTHENTICATED", m)),
        }
    } else {
        account
    };
    if parts.len() == 3 && parts[0] == "apps" && parts[2] == "public-links" {
        let (reply, rx) = mpsc::channel();
        return send(&mut stream, if req.method == "POST" {
            let _ = tx.send(Op::CreateLink { repo: parts[1].to_owned(), account, reply });
            match rx.recv() {
                Ok(Ok((link, token))) => json_response(200, &json!({ "link": link, "token": token })),
                Ok(Err((status, body))) => json_response(status, &body),
                Err(_) => error(503, "UNAVAILABLE", "server stopping"),
            }
        } else {
            let (r2, rx2) = mpsc::channel();
            let _ = tx.send(Op::Links { repo: parts[1].to_owned(), reply: r2 });
            json_response(200, &json!({ "links": rx2.recv().unwrap_or_default() }))
        });
    }
    if parts.len() < 3 || parts[0] != "apps" {
        return send(&mut stream, error(404, "NOT_FOUND", "unknown route"));
    }
    let repo = parts[1].to_owned();

    let resp = match (req.method.as_str(), parts[2], parts.get(3)) {
        ("POST", "intents" | "views", None) => {
            let Ok(v) = serde_json::from_slice::<Value>(&req.body) else {
                return send(&mut stream, error(400, "BAD_REQUEST", "body is not JSON"));
            };
            let Some(m) = v["method"].as_str() else {
                return send(&mut stream, error(400, "BAD_REQUEST", "missing method"));
            };
            let args = if v["args"].is_null() { json!({}) } else { v["args"].clone() };
            let (reply, rx) = mpsc::channel();
            let view = parts[2] == "views";
            let _ = tx.send(Op::Run { repo, account, method: m.to_owned(), args, view, reply });
            match rx.recv() {
                Ok(Ok((index, result))) => {
                    let mut out = json!({ "index": index, "result": result, "receipt": null });
                    if !view {
                        out["events"] = json!([]);
                    }
                    json_response(200, &out)
                }
                Ok(Err((status, body))) => json_response(status, &body),
                Err(_) => error(503, "UNAVAILABLE", "server stopping"),
            }
        }
        ("POST", "blobs", None) => {
            let mime = req.header("Content-Type").unwrap_or("application/octet-stream").to_owned();
            let size = req.body.len();
            let (reply, rx) = mpsc::channel();
            let _ = tx.send(Op::Upload { repo, bytes: req.body, mime, reply });
            match rx.recv() {
                Ok(Ok((index, id))) => json_response(200, &json!({ "blobId": id, "id": id, "size": size, "index": index })),
                Ok(Err((status, body))) => json_response(status, &body),
                Err(_) => error(503, "UNAVAILABLE", "server stopping"),
            }
        }
        ("POST", "files", None) => {
            let size = req.body.len();
            let sha = hex(&Sha256::digest(&req.body));
            let (reply, rx) = mpsc::channel();
            let _ = tx.send(Op::UploadFile { repo, account, bytes: req.body, reply });
            match rx.recv() {
                Ok(Ok((index, id))) => json_response(200, &json!({ "id": id, "blobId": id, "size": size, "sha256": sha, "index": index })),
                Ok(Err((status, body))) => json_response(status, &body),
                Err(_) => error(503, "UNAVAILABLE", "server stopping"),
            }
        }
        ("GET", "blobs", Some(id)) => {
            let (reply, rx) = mpsc::channel();
            let _ = tx.send(Op::Blob { repo, id: (*id).to_owned(), reply });
            match rx.recv().ok().flatten() {
                Some((bytes, mime)) => HttpResponse::new(200, &mime, bytes).with_header("Cache-Control", "private, max-age=31536000, immutable"),
                None => error(404, "NOT_FOUND", "the app holds no such blob"),
            }
        }
        ("GET", "events", None) => return stream_events(&mut stream, &tx, repo, account),
        _ => error(404, "NOT_FOUND", "unknown route"),
    };
    send(&mut stream, resp);
}

fn main() {
    let cfg = parse_args();
    let component = match &cfg.component {
        Some(p) => fs::read(p).unwrap_or_else(|e| panic!("{}: {e}", p.display())),
        None => {
            let app = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../app");
            let target = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/guest");
            eprintln!("building the git-repo component from {} ...", app.display());
            calimero_app_build::build_component(&app, &target)
                .unwrap_or_else(|e| panic!("build {}: {e}", app.display()))
                .component
        }
    };
    let org = Org::new().admins(cfg.admins.clone()).members(cfg.members.clone()).guests(cfg.guests.clone());
    let mut accounts = vec![("owner".to_owned(), "owner".to_owned())];
    accounts.extend(cfg.admins.iter().map(|a| (a.clone(), "admin".to_owned())));
    accounts.extend(cfg.members.iter().map(|a| (a.clone(), "member".to_owned())));
    accounts.extend(cfg.guests.iter().map(|a| (a.clone(), "guest".to_owned())));

    let (tx, rx) = mpsc::channel();
    let (data, repos) = (cfg.data.clone(), cfg.repos.clone());
    let verify_new = cfg.verify;
    let _apps = thread::spawn(move || apps_thread(data, repos, org, accounts, component, verify_new, rx));

    let listener = TcpListener::bind(&cfg.listen).unwrap_or_else(|e| panic!("listen on {}: {e}", cfg.listen));
    eprintln!("devserver on http://{}  repos: {}  (not attested, not sealed: loopback only)", cfg.listen, cfg.repos.join(", "));
    for stream in listener.incoming().flatten() {
        let (tx, web) = (tx.clone(), cfg.web.clone());
        let _ = thread::spawn(move || handle(stream, tx, web));
    }
}

// ------------------------------------------------------------------------------- visitors

/// What a public link token's key is derived under, as on a node (`proof::PUBLIC_LINK_DOMAIN`).
const PUBLIC_LINK_DOMAIN: &[u8] = b"calimero.public-link.v1\0";
const VISITOR_DOMAIN: &[u8] = b"calimero.visitor.v1\0";

/// A public link token's public key, hex: Ed25519 with seed SHA-256(domain || token).
fn public_link_key(token: &str) -> String {
    let seed: [u8; 32] = Sha256::digest([PUBLIC_LINK_DOMAIN, token.as_bytes()].concat()).into();
    hex(&ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key().to_bytes())
}

fn new_token() -> String {
    let mut buf = [0u8; 24];
    if fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf)).is_err() {
        buf.copy_from_slice(&Sha256::digest(now_ms().to_le_bytes())[..24]);
    }
    hex(&buf)
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// Checks `<token>.<key>.<at>.<signature>`: the visitor's key signed
/// `"calimero.visitor.v1\0" || link || 0 || key || 0 || at` within five minutes of now.
/// Answers the link's key and the visitor's key.
fn check_visitor(cred: &str) -> Result<(String, String), &'static str> {
    use ed25519_dalek::Verifier as _;
    let mut it = cred.split('.');
    let (Some(token), Some(key), Some(at), Some(sig), None) = (it.next(), it.next(), it.next(), it.next(), it.next()) else {
        return Err("a visitor credential is vis1.<token>.<key>.<at>.<signature>");
    };
    let at: u64 = at.parse().map_err(|_| "a visitor's proof time is Unix seconds")?;
    if at.abs_diff(now_ms() / 1000) > 300 {
        return Err("the visitor's proof is too old or from the future: sign it again");
    }
    let public: [u8; 32] = unhex(key).and_then(|k| k.try_into().ok()).ok_or("a visitor key is 64 lowercase hex")?;
    let vk = ed25519_dalek::VerifyingKey::from_bytes(&public).map_err(|_| "a visitor key is not an Ed25519 key")?;
    let sig = unhex(sig).and_then(|s| ed25519_dalek::Signature::from_slice(&s).ok()).ok_or("a visitor's signature is hex")?;
    let link = public_link_key(token);
    let mut msg = VISITOR_DOMAIN.to_vec();
    msg.extend_from_slice(link.as_bytes());
    msg.push(0);
    msg.extend_from_slice(key.as_bytes());
    msg.push(0);
    msg.extend_from_slice(at.to_string().as_bytes());
    vk.verify(&msg, &sig).map_err(|_| "the visitor's proof is not signed with its key")?;
    Ok((link, key.to_owned()))
}

/// The link and key of a journal/run account `vis:<link>:<key>`.
fn visitor_parts(account: &str) -> Option<(&str, &str)> {
    account.strip_prefix("vis:")?.split_once(':')
}
