// The web interface: a single page that reads repository metadata from the app's views
// (instant, no download) and file contents from the packs it reads itself (git.js).

import { ApiError, Repo, devInfo, session } from "./api.js";
import { diffLines, diffTrees, fileDiff } from "./diff.js";
import { isBinary, text } from "./git.js";
import { zip } from "./zip.js";
import { ago, bytes, date, esc, extOf, graphRows, highlight, icon, langOf, markdown, short } from "./render.js";

const $ = (sel, root = document) => root.querySelector(sel);
const main = () => $("#main");
const repos = new Map();
let dev = { repos: [], accounts: [] };
let stopEvents = null;
let liveRepo = null;

const repoOf = (name) => {
  if (!repos.has(name)) repos.set(name, new Repo(name));
  return repos.get(name);
};
const enc = encodeURIComponent;
const plural = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
const branchName = (ref) => ref.replace(/^refs\/(heads|tags)\//, "");
const link = (repo, ...parts) => `#/r/${enc(repo)}/${parts.map((p) => p).join("/")}`;

// ------------------------------------------------------------------ shell

function renderShell() {
  const acct = dev.accounts.find((a) => a.account === session.account);
  $("#account").innerHTML = `
    <label class="acct" title="Development accounts: on a cluster this is your passkey session">
      <span class="avatar">${session.visitor ? "?" : esc(session.account[0]?.toUpperCase())}</span>
      <select id="acct-select">${dev.accounts.map((a) => `<option value="${esc(a.account)}" ${a.account === session.account ? "selected" : ""}>${esc(a.account)} · ${esc(a.role)}</option>`).join("")}
        <option value="visitor" ${session.visitor ? "selected" : ""}>signed out · public link</option></select>
    </label>`;
  $("#acct-select").onchange = (e) => { session.account = e.target.value; repos.clear(); route(); renderShell(); };
  if (!acct && !session.visitor && dev.accounts.length) session.account = dev.accounts[0].account;
  document.body.classList.toggle("visitor", session.visitor);
}

function loading(msg = "Loading…") { main().innerHTML = `<div class="empty"><div class="spinner"></div>${esc(msg)}</div>`; }

function fail(e) {
  const forbidden = e instanceof ApiError && (e.status === 403 || e.code === "Forbidden" || e.status === 404);
  main().innerHTML = `<div class="empty error"><h2>${forbidden ? "No access" : "Something went wrong"}</h2><p>${esc(e.message)}</p>
    ${forbidden ? `<p class="muted">You are signed in as <b>${esc(session.account)}</b>. Pick another account at the top right.</p>` : ""}</div>`;
  console.error(e);
}

function repoHeader(name, tab, settings) {
  const tabs = [
    ["code", "Code", "code", link(name, "")],
    ["commits", "Commits", "commit", link(name, "commits", enc(settings?.head ? branchName(settings.head) : "HEAD"))],
    ["branches", "Branches", "branch", link(name, "branches")],
    ["tags", "Tags", "tag", link(name, "tags")],
    ["pulls", "Pull requests", "pr", link(name, "pulls")],
    ["issues", "Issues", "issue", link(name, "issues")],
    ["activity", "Activity", "pulse", link(name, "activity")],
    ["insights", "Insights", "chart", link(name, "insights")],
    ["settings", "Settings", "gear", link(name, "settings")],
  ];
  return `
  <div class="repohead">
    <div class="repotitle">
      <a href="#/" class="muted">${esc(location.hostname)}</a><span class="sep">/</span><a href="${link(name, "")}"><b>${esc(name)}</b></a>
      ${visibilityBadge(settings?.visibility)}
      <span class="badge warn" title="The devserver is not a cluster: nothing here is attested or sealed">dev server · not attested</span>
    </div>
    <div class="repoactions"><button class="btn primary" id="clone-btn">${icon("code")} Clone</button></div>
  </div>
  ${session.visitor ? `<p class="note visitor-note">${icon("globe")} You are reading this repository signed out, through a public link. Everything here is read-only.</p>` : ""}
  <nav class="tabs">${tabs.map(([id, label, ic, href]) => `<a href="${href}" class="${id === tab ? "on" : ""}">${icon(ic)}${label}</a>`).join("")}</nav>`;
}

function visibilityBadge(v = "private") {
  const [ic, label, tip] = {
    private: ["lock", "Private", "Only the organization's members can read it"],
    internal: ["shield", "Internal", "Any signed-in account on the cluster can read it"],
    public: ["globe", "Public", "Anyone with a public link can read it, signed out"],
  }[v] || ["lock", v, ""];
  return `<span class="badge vis-${esc(v)}" title="${tip}">${icon(ic)} ${label}</span>`;
}

function wireClone(name) {
  const btn = $("#clone-btn");
  if (!btn) return;
  btn.onclick = () => {
    const url = `mero://${location.host}/${name}`;
    const dlg = document.createElement("dialog");
    dlg.className = "modal";
    dlg.innerHTML = `
      <h3>Clone ${esc(name)}</h3>
      <p class="muted">Git talks to the cluster through the <code>git-remote-mero</code> helper. Install it once:</p>
      <pre class="cmd">helper/install.sh        # puts git-remote-mero and git-mero on PATH</pre>
      <p class="muted">Then use git as usual:</p>
      <div class="copyrow"><pre class="cmd" id="clone-cmd">${session.visitor ? `git clone "${esc(url)}?link=${esc(session.link(name) || "TOKEN")}"` : `MERO_TOKEN=${esc(session.account)} git clone ${esc(url)}`}</pre><button class="btn" id="copy">${icon("copy")}</button></div>
      <p class="small muted">On a real cluster the URL points at <code>meroctl proxy</code>, which verifies the cluster's TDX attestation and seals every request; no token is needed. This dev server is neither attested nor sealed.</p>
      <form method="dialog"><button class="btn">Close</button></form>`;
    document.body.append(dlg);
    dlg.showModal();
    $("#copy", dlg).onclick = () => navigator.clipboard?.writeText($("#clone-cmd", dlg).textContent);
    dlg.addEventListener("close", () => dlg.remove());
  };
}

function live(name, onEvent) {
  if (liveRepo === name && stopEvents) return;
  stopEvents?.();
  liveRepo = name;
  stopEvents = repoOf(name).events((kind, data) => {
    const repo = repoOf(name);
    if (kind === "Pushed" || kind === "Compacted") repo.invalidate();
    const msg = {
      Pushed: () => `${data.pusher} pushed to ${data.refs.map(branchName).join(", ")}`,
      Compacted: () => "Pack manifest compacted",
      SettingsChanged: () => `Settings changed by ${data.by}`,
      PullChanged: () => `${data.by}: pull request #${data.number} ${data.kind}`,
      IssueChanged: () => `${data.by}: issue #${data.number} ${data.kind}`,
      Verified: () => `Verification #${data.id} ${data.state}${data.reason ? `: ${data.reason}` : ""}`,
    }[kind];
    if (msg) toast(msg());
    onEvent?.(kind, data);
  });
}

function toast(msg) {
  const t = document.createElement("div");
  t.className = "toast";
  t.innerHTML = `${icon("pulse")} ${esc(msg)} <a href="#" onclick="location.reload();return false">Refresh</a>`;
  document.body.append(t);
  setTimeout(() => t.remove(), 7000);
}

async function withObjects(repo, label = "Reading repository objects") {
  if (repo.objects) return repo.objects;
  const bar = document.createElement("div");
  bar.className = "progress";
  bar.innerHTML = `<span>${esc(label)}…</span><div><i style="width:0%"></i></div>`;
  $("#progress-slot")?.replaceChildren(bar);
  const store = await repo.loadObjects((done, total, n) => {
    $("i", bar).style.width = `${total ? (100 * done) / total : 100}%`;
    $("span", bar).textContent = `${label}: pack ${done}/${total} · ${bytes(n)} · checked in this browser`;
  });
  setTimeout(() => bar.remove(), 600);
  return store;
}

async function resolve(repo, refs, ref) {
  if (ref === "HEAD") ref = refs.head;
  for (const name of [ref, `refs/heads/${ref}`, `refs/tags/${ref}`]) {
    const r = refs.refs.find((x) => x.name === name);
    if (r) return { name: r.name, oid: r.oid };
  }
  if (/^([0-9a-f]{40}|[0-9a-f]{64})$/.test(ref)) return { name: ref, oid: ref };
  return null;
}

function refPicker(name, refs, current, path, kind = "tree") {
  const branches = refs.refs.filter((r) => r.name.startsWith("refs/heads/"));
  const tags = refs.refs.filter((r) => r.name.startsWith("refs/tags/"));
  const opt = (r) => `<option value="${esc(branchName(r.name))}" ${r.name === current ? "selected" : ""}>${esc(branchName(r.name))}</option>`;
  return `<label class="picker">${icon(current.startsWith("refs/tags/") ? "tag" : "branch")}
    <select data-kind="${kind}" data-path="${esc(path)}" id="ref-picker">
      <optgroup label="Branches">${branches.map(opt).join("")}</optgroup>
      ${tags.length ? `<optgroup label="Tags">${tags.map(opt).join("")}</optgroup>` : ""}
    </select></label>`;
}

function wirePicker(name) {
  const p = $("#ref-picker");
  if (p) p.onchange = () => { location.hash = link(name, p.dataset.kind, enc(p.value), p.dataset.path).replace(/\/$/, ""); };
}

function crumbs(name, ref, path) {
  const parts = path ? path.split("/") : [];
  const items = [`<a href="${link(name, "tree", enc(ref))}"><b>${esc(name)}</b></a>`];
  parts.forEach((p, i) => {
    const sub = parts.slice(0, i + 1).join("/");
    items.push(i === parts.length - 1 ? `<b>${esc(p)}</b>` : `<a href="${link(name, "tree", enc(ref), sub)}">${esc(p)}</a>`);
  });
  return `<div class="crumbs">${items.join('<span class="sep">/</span>')}</div>`;
}

// ------------------------------------------------------------------ pages

async function pageHome() {
  stopEvents?.(); stopEvents = null; liveRepo = null;
  main().innerHTML = `
    <section class="hero">
      <h1>Repositories</h1>
      <p class="muted">Each repository is one Calimero app instance: its refs and history live in the app's replicated state, its objects in packs only your browser and attested nodes can read.</p>
    </section>
    <form class="row newrepo" id="newrepo"><input name="name" placeholder="new-repository" pattern="[a-z0-9][a-z0-9._\\-]{0,63}" required aria-label="Repository name">
      <button class="btn primary">New repository</button><span class="muted small">On a cluster: <code>meroctl instance create</code> with the git-repo package.</span></form>
    <div class="cards" id="cards">${dev.repos.map((r) => `<a class="card" href="${link(r, "")}"><div class="cardtitle">${icon("code")} ${esc(r)}</div><div class="muted small" data-repo="${esc(r)}">…</div></a>`).join("")}</div>`;
  $("#newrepo").onsubmit = async (e) => {
    e.preventDefault();
    const name = new FormData(e.target).get("name");
    const r = await fetch("/dev/repos", { method: "POST", body: JSON.stringify({ name }) });
    if (!r.ok) return alert((await r.json()).message);
    dev = await devInfo();
    location.hash = link(name, "");
  };
  for (const r of dev.repos) {
    repoOf(r).view("settings").then((s) => {
      const el = $(`[data-repo="${CSS.escape(r)}"]`);
      if (el) el.textContent = `${s.commits} commits · ${s.packs} packs · ${bytes(s.packBytes)} · default ${branchName(s.head)}`;
    }).catch((e) => { const el = $(`[data-repo="${CSS.escape(r)}"]`); if (el) el.textContent = e.message; });
  }
}

async function pageCode(name, refArg, path, asBlob) {
  const repo = repoOf(name);
  loading();
  const [refs, settings] = await Promise.all([repo.view("refs"), repo.view("settings")]);
  live(name, () => {});
  if (!refs.refs.length) return pageEmpty(name, settings);
  const ref = await resolve(repo, refs, refArg || "HEAD");
  if (!ref) throw new Error(`no branch, tag or commit named ${refArg}`);
  const shown = branchName(ref.name);
  const tip = await repo.view("commit", { oid: ref.oid });
  const history = await repo.view("log", { start: ref.oid, skip: 0, limit: 1000 });

  main().innerHTML = `${repoHeader(name, "code", settings)}
    <div id="progress-slot"></div>
    <div class="layout">
      <div class="primary">
        <div class="toolbar">${refPicker(name, refs, ref.name, path, asBlob ? "blob" : "tree")}
          <span class="muted small">${plural(refs.refs.filter((r) => r.name.startsWith("refs/heads/")).length, "branch", "branches")} · ${plural(refs.refs.filter((r) => r.name.startsWith("refs/tags/")).length, "tag")}</span>
          <span class="grow"></span>${path ? crumbs(name, shown, path) : ""}
          <button class="btn sm" id="zip-btn" title="Download the files at ${esc(shown)} as a ZIP">Download ZIP</button>
          <form class="search" id="code-search"><input name="q" placeholder="Search code on ${esc(shown)}" aria-label="Search code"></form></div>
        ${tip ? `<div class="lastcommit"><span class="avatar sm">${esc(tip.author[0]?.toUpperCase())}</span><b>${esc(tip.author)}</b>
          <a href="${link(name, "commit", tip.oid)}" class="subject">${esc(tip.subject)}</a><span class="grow"></span>
          <a href="${link(name, "commit", tip.oid)}" class="mono muted">${short(tip.oid)}</a><span class="muted">· ${ago(tip.time)}</span>
          <a href="${link(name, "commits", enc(shown))}" class="muted">${icon("commit")} ${history.length}${history.length >= 1000 ? "+" : ""} commits</a></div>` : ""}
        <div id="content"><div class="empty"><div class="spinner"></div></div></div>
      </div>
      <aside class="side" id="side"></aside>
    </div>`;
  wirePicker(name); wireClone(name);
  $("#code-search").onsubmit = (e) => { e.preventDefault(); const q = new FormData(e.target).get("q"); if (q) location.hash = `${link(name, "search")}?ref=${enc(shown)}&q=${enc(q)}`; };
  $("#zip-btn").onclick = async () => {
    const btn = $("#zip-btn"); btn.disabled = true; btn.textContent = "Packing…";
    try {
      const store = await withObjects(repo);
      const files = await store.walk((await store.commit(ref.oid)).tree, "", [], 20000);
      const prefix = `${name}-${shown.replace(/\//g, "-")}/`;
      const blob = zip(await Promise.all(files.filter((f) => f.mode !== "160000").map(async (f) => ({ path: prefix + f.path, mode: f.mode, data: (await store.get(f.oid)).data }))));
      const a = document.createElement("a");
      a.href = URL.createObjectURL(blob); a.download = `${prefix.slice(0, -1)}.zip`; a.click();
    } catch (e) { alert(e.message); } finally { btn.disabled = false; btn.textContent = "Download ZIP"; }
  };
  sidebar(name, settings, refs);

  const store = await withObjects(repo);
  const commit = await store.commit(ref.oid);
  const entry = await store.entryAt(commit.tree, path ? path.split("/") : []);
  if (!entry) { $("#content").innerHTML = `<div class="empty">Nothing at <code>${esc(path)}</code> on ${esc(shown)}.</div>`; return; }
  if (entry.mode.startsWith("4")) await renderTree(name, store, shown, ref.oid, path, entry.oid);
  else await renderFile(name, store, shown, path, entry);
  languages(store, commit.tree);
}

function pageEmpty(name, settings) {
  const url = `mero://${location.host}/${name}`;
  main().innerHTML = `${repoHeader(name, "code", settings)}
    <div class="box setup"><h3>This repository is empty</h3>
      <p class="muted">Push an existing repository with the <code>git-remote-mero</code> helper:</p>
      <pre class="cmd">git remote add origin ${esc(url)}
MERO_TOKEN=${esc(session.account)} git push -u origin main</pre>
      <p class="muted">or start from scratch:</p>
      <pre class="cmd">git init -b main && echo "# ${esc(name)}" > README.md && git add . && git commit -m "First commit"
git remote add origin ${esc(url)} && MERO_TOKEN=${esc(session.account)} git push -u origin main</pre></div>`;
  wireClone(name);
  live(name, (kind) => { if (kind === "Pushed") route(); });
}

async function renderTree(name, store, shown, tipOid, path, treeOid) {
  const entries = await store.tree(treeOid);
  const up = path ? `<tr><td colspan="3"><a href="${link(name, "tree", enc(shown), path.split("/").slice(0, -1).join("/"))}" class="muted">..</a></td></tr>` : "";
  $("#content").innerHTML = `<table class="files">${up}${entries.map((e) => {
    const dir = e.mode.startsWith("4"), sub = path ? `${path}/${e.name}` : e.name;
    const kind = dir ? "tree" : e.mode === "160000" ? null : "blob";
    return `<tr data-name="${esc(e.name)}"><td class="fname">${icon(dir ? "folder" : "file", dir ? "dir" : "")}
      ${kind ? `<a href="${link(name, kind, enc(shown), sub)}">${esc(e.name)}</a>` : `${esc(e.name)} <span class="muted">(submodule)</span>`}</td>
      <td class="fmsg muted"></td><td class="fage muted"></td></tr>`;
  }).join("")}</table><div id="readme"></div>`;

  const readme = entries.find((e) => /^readme(\.md|\.markdown|\.txt)?$/i.test(e.name) && !e.mode.startsWith("4"));
  if (readme) {
    const o = await store.get(readme.oid);
    $("#readme").innerHTML = `<div class="box readme"><div class="boxhead">${icon("file")} ${esc(readme.name)}</div>
      <div class="markdown">${/\.md|\.markdown$/i.test(readme.name) ? markdown(text(o.data)) : `<pre>${esc(text(o.data))}</pre>`}</div></div>`;
  }
  lastChanges(name, store, tipOid, path, entries).catch(console.error);
}

/** For each entry of a folder, the latest commit (first-parent walk) that changed it. */
async function lastChanges(name, store, tipOid, path, entries) {
  const parts = path ? path.split("/") : [];
  const pending = new Map(entries.map((e) => [e.name, e.oid]));
  let oid = tipOid;
  let c = await store.commit(oid);
  for (let steps = 0; pending.size && steps < 400; steps++) {
    const parent = c.parents[0] ? await store.commit(c.parents[0]).catch(() => null) : null;
    const here = await store.entryAt(c.tree, parts);
    const there = parent ? await store.entryAt(parent.tree, parts) : null;
    const hereList = here ? await store.tree(here.oid) : [];
    const thereList = there && there.mode.startsWith("4") ? await store.tree(there.oid) : [];
    for (const [n] of [...pending]) {
      const a = hereList.find((e) => e.name === n)?.oid, b = thereList.find((e) => e.name === n)?.oid;
      if (a !== b) {
        pending.delete(n);
        const row = $(`tr[data-name="${CSS.escape(n)}"]`);
        if (row) {
          $(".fmsg", row).innerHTML = `<a href="${link(name, "commit", oid)}" class="muted">${esc(c.subject)}</a>`;
          $(".fage", row).textContent = ago(c.author?.time);
        }
      }
    }
    if (!parent) break;
    oid = c.parents[0]; c = parent;
  }
}

async function renderFile(name, store, shown, path, entry) {
  const o = await store.get(entry.oid);
  const ext = extOf(path);
  const blobUrl = URL.createObjectURL(new Blob([o.data]));
  const head = `<div class="boxhead">${icon("file")} <b>${esc(path.split("/").pop())}</b>
    <span class="muted small">${isBinary(o.data) ? "binary" : `${text(o.data).replace(/\n$/, "").split("\n").length} lines`} · ${bytes(o.data.length)}</span><span class="grow"></span>
    ${isBinary(o.data) ? "" : `<a class="btn sm" href="${link(name, "blame", enc(shown), path)}">Blame</a>`}
    <a class="btn sm" href="${link(name, "history", enc(shown), path)}">History</a>
    <a class="btn sm" href="${blobUrl}" download="${esc(path.split("/").pop())}">Download</a></div>`;
  let body;
  if (/^(png|jpe?g|gif|webp|svg|ico)$/.test(ext)) {
    const typed = URL.createObjectURL(new Blob([o.data], { type: ext === "svg" ? "image/svg+xml" : `image/${ext === "jpg" ? "jpeg" : ext}` }));
    body = `<div class="imgview"><img src="${typed}" alt="${esc(path)}"></div>`;
  } else if (isBinary(o.data)) {
    body = `<div class="empty">Binary file not shown.</div>`;
  } else if (ext === "md") {
    body = `<div class="markdown">${markdown(text(o.data))}</div>`;
  } else {
    const lines = text(o.data).replace(/\n$/, "").split("\n");
    body = `<table class="code">${lines.map((l, i) => `<tr id="L${i + 1}"><td class="ln"><a href="#" data-line="${i + 1}">${i + 1}</a></td><td class="lc">${highlight(l, ext) || " "}</td></tr>`).join("")}</table>`;
  }
  $("#content").innerHTML = `<div class="box file">${head}${body}</div>`;
}

async function sidebar(name, settings, refs) {
  const activity = await repoOf(name).view("activity", { limit: 6 }).catch(() => []);
  const protectedList = settings.protected.map(branchName);
  $("#side").innerHTML = `
    <div class="sidebox"><h4>About</h4>
      <p class="small">A git repository hosted as a Calimero app. History and refs are replicated by the app's Raft log; file contents are read in your browser from the packs.</p>
      <ul class="facts small">
        <li>${icon("branch")} Default branch <b>${esc(branchName(settings.head))}</b></li>
        <li>${icon("shield")} Protected: ${protectedList.length ? protectedList.map((b) => `<code>${esc(b)}</code>`).join(" ") : "<span class=muted>none</span>"}</li>
        <li>${icon("commit")} ${settings.commits} commits indexed</li>
        <li>${icon("file")} ${settings.packs} packs · ${bytes(settings.packBytes)} · epoch ${settings.epoch}</li>
        <li>${icon("shield")} Push verification: <b>${esc(settings.verification)}</b></li>
        <li>${icon("lock")} You can ${settings.canAdmin ? "administer" : settings.canWrite ? "push" : "read"}</li>
      </ul></div>
    <div class="sidebox" id="langs"><h4>Languages</h4><div class="muted small">Reading files…</div></div>
    <div class="sidebox"><h4>Recent activity <a class="small muted" href="${link(name, "activity")}">all</a></h4>
      ${activity.length ? `<ul class="feed">${activity.map((p) => `<li><span class="dot"></span><span><b>${esc(p.pusher)}</b> ${describePush(p)}<br><span class="muted small">${ago(Number(p.ts) / 1000)}</span></span></li>`).join("")}</ul>` : `<p class="muted small">No pushes yet.</p>`}
    </div>`;
}

async function languages(store, treeOid) {
  const files = await store.walk(treeOid, "", [], 1500);
  const sizes = new Map();
  let total = 0;
  for (const f of files) {
    const [lang, color] = langOf(f.path);
    const o = await store.get(f.oid).catch(() => null);
    if (!o || isBinary(o.data)) continue;
    const cur = sizes.get(lang) || { n: 0, color };
    cur.n += o.data.length; total += o.data.length;
    sizes.set(lang, cur);
  }
  const list = [...sizes.entries()].sort((a, b) => b[1].n - a[1].n);
  const el = $("#langs");
  if (!el) return;
  el.innerHTML = `<h4>Languages</h4>${total ? `<div class="langbar">${list.map(([, v]) => `<i style="width:${(100 * v.n) / total}%;background:${v.color}"></i>`).join("")}</div>
    <ul class="langs small">${list.map(([l, v]) => `<li><span class="sw" style="background:${v.color}"></span>${esc(l)} <span class="muted">${((100 * v.n) / total).toFixed(1)}%</span></li>`).join("")}</ul>` : `<p class="muted small">No text files.</p>`}`;
}

function describePush(p) {
  return p.updates.map((u) => {
    const n = esc(branchName(u.name));
    const kind = u.name.startsWith("refs/tags/") ? "tag" : "branch";
    if (!u.old) return `created ${kind} <code>${n}</code>`;
    if (!u.new) return `deleted ${kind} <code>${n}</code>`;
    return `pushed ${p.commits ? `${p.commits} commit${p.commits > 1 ? "s" : ""} ` : ""}to <code>${n}</code>`;
  }).join(", ");
}

async function pageCommits(name, refArg, path) {
  const repo = repoOf(name);
  loading();
  const [refs, settings] = await Promise.all([repo.view("refs"), repo.view("settings")]);
  live(name, () => {});
  const ref = await resolve(repo, refs, refArg || "HEAD");
  if (!ref) { main().innerHTML = `${repoHeader(name, "commits", settings)}<div class="empty">No commits yet.</div>`; wireClone(name); return; }
  let commits = await repo.view("log", { start: ref.oid, skip: 0, limit: 300 });
  let title = `Commits on <code>${esc(branchName(ref.name))}</code>`;
  main().innerHTML = `${repoHeader(name, "commits", settings)}<div id="progress-slot"></div>
    <div class="toolbar">${refPicker(name, refs, ref.name, path || "", path ? "history" : "commits")}<h2 class="inline" id="ctitle">${title}</h2></div>
    <div id="clist"><div class="empty"><div class="spinner"></div></div></div>`;
  wirePicker(name); wireClone(name);
  if (path) {
    // File history: the first-parent commits that changed this path, from the packs.
    const store = await withObjects(repo);
    const parts = path.split("/");
    const keep = [];
    for (const c of commits) {
      const obj = await store.commit(c.oid);
      const parent = obj.parents[0] ? await store.commit(obj.parents[0]) : null;
      const a = (await store.entryAt(obj.tree, parts))?.oid, b = parent ? (await store.entryAt(parent.tree, parts))?.oid : undefined;
      if (a !== b) keep.push(c);
    }
    commits = keep;
    $("#ctitle").innerHTML = `History of <code>${esc(path)}</code> on <code>${esc(branchName(ref.name))}</code>`;
  }
  const graph = path ? [] : graphRows(commits);
  $("#clist").innerHTML = commits.length ? `<ul class="commits ${path ? "nograph" : ""}">${commits.map((c, i) => `
    <li>${graph[i] || ""}<div class="cmain"><a class="subject" href="${link(name, "commit", c.oid)}">${esc(c.subject)}</a>
      <div class="muted small"><span class="avatar xs">${esc(c.author[0]?.toUpperCase())}</span> <b>${esc(c.author)}</b> committed ${ago(c.time)} · ${date(c.time)}${c.parents.length > 1 ? ' · <span class="pill">merge</span>' : ""}</div></div>
      <a class="mono btn sm" href="${link(name, "commit", c.oid)}">${short(c.oid)}</a>
      <a class="btn sm" title="Browse files at this commit" href="${link(name, "tree", c.oid)}">${icon("code")}</a></li>`).join("")}</ul>`
    : `<div class="empty">No commits.</div>`;
}

async function pageCommit(name, oid) {
  const repo = repoOf(name);
  loading();
  const [settings, meta] = await Promise.all([repo.view("settings"), repo.view("commit", { oid })]);
  main().innerHTML = `${repoHeader(name, "commits", settings)}<div id="progress-slot"></div><div id="commitbody"><div class="empty"><div class="spinner"></div></div></div>`;
  wireClone(name); live(name);
  const store = await withObjects(repo);
  const c = await store.commit(oid);
  const parent = c.parents[0] ? await store.commit(c.parents[0]) : null;
  const changes = await diffTrees(store, parent?.tree ?? null, c.tree);
  const files = await Promise.all(changes.map((ch) => fileDiff(store, ch)));
  const body = c.message.split("\n").slice(1).join("\n").trim();
  const adds = files.reduce((s, f) => s + f.adds, 0), dels = files.reduce((s, f) => s + f.dels, 0);
  $("#commitbody").innerHTML = `
    <div class="box commithead"><h2>${esc(c.subject)}</h2>${body ? `<pre class="cbody">${esc(body)}</pre>` : ""}
      <div class="cmeta"><span class="avatar sm">${esc(c.author.name[0]?.toUpperCase())}</span><b>${esc(c.author.name)}</b>
        <span class="muted">&lt;${esc(c.author.email)}&gt; committed ${ago(c.author.time)}</span><span class="grow"></span>
        <span class="muted small">${c.parents.length ? `${c.parents.length > 1 ? "parents" : "parent"} ${c.parents.map((p) => `<a class="mono" href="${link(name, "commit", p)}">${short(p)}</a>`).join(" + ")}` : "root commit"} · commit <span class="mono">${short(oid)}</span></span>
        <a class="btn sm" href="${link(name, "tree", oid)}">Browse files</a></div>
      ${meta ? "" : `<p class="small muted">This commit is not in the app's commit index.</p>`}</div>
    ${diffSummary(files, adds, dels)}${files.map((f, i) => renderFileDiff(f, i)).join("")}`;
  wireDiffs();
}

function diffSummary(files, adds, dels) {
  return `<div class="diffsum"><b>${files.length}</b> file${files.length === 1 ? "" : "s"} changed <span class="add">+${adds}</span> <span class="del">−${dels}</span>
    <ul class="filelist">${files.map((f, i) => `<li><a href="#" data-jump="f${i}"><span class="st st-${f.status}">${f.status[0].toUpperCase()}</span> ${esc(f.path)}</a> <span class="add small">+${f.adds}</span> <span class="del small">−${f.dels}</span></li>`).join("")}</ul></div>`;
}

/** `notes`: line comments of a pull request, path -> new-side line -> [events]; with
 * `commentable`, clicking a new-side line number opens a comment box there. */
function renderFileDiff(f, i, notes = null, commentable = false) {
  const ext = extOf(f.path);
  const here = notes?.[f.path] || {};
  const thread = (line) => (here[line] || []).map((e) => `<tr class="note"><td colspan="3"><div class="inline-note"><span class="avatar xs">${esc(e.who[0]?.toUpperCase())}</span> <b>${esc(e.who)}</b> <span class="muted small">${ago(Number(e.ts) / 1000)}</span><div class="markdown">${markdown(e.body)}</div></div></td></tr>`).join("");
  let body;
  if (f.binary) body = `<div class="empty small">Binary file ${f.status}.</div>`;
  else if (f.tooLarge) body = `<div class="empty small">Diff too large to show.</div>`;
  else if (!f.hunks.length) body = `<div class="empty small">No textual change (mode or empty file).</div>`;
  else body = `<table class="diff">${f.hunks.map((h) => `<tr class="hunk"><td colspan="3">${esc(h.header)}</td></tr>${h.lines.map((l) => `
      <tr class="${l.op === "+" ? "ins" : l.op === "-" ? "rem" : ""}"><td class="ln">${l.a ?? ""}</td><td class="ln ${commentable && l.b ? "cmt" : ""}" ${commentable && l.b ? `data-path="${esc(f.path)}" data-line="${l.b}" title="Comment on this line"` : ""}>${l.b ?? ""}</td><td class="lc"><span class="op">${l.op}</span>${highlight(l.text, ext) || " "}</td></tr>${l.b ? thread(l.b) : ""}`).join("")}`).join("")}</table>`;
  return `<div class="box filediff" id="f${i}"><div class="boxhead"><button class="fold" title="Collapse">▾</button><span class="st st-${f.status}">${f.status[0].toUpperCase()}</span><b class="mono">${esc(f.path)}</b><span class="grow"></span><span class="add small">+${f.adds}</span> <span class="del small">−${f.dels}</span></div>${body}</div>`;
}

function wireDiffs() {
  document.querySelectorAll("[data-jump]").forEach((a) => (a.onclick = (e) => { e.preventDefault(); document.getElementById(a.dataset.jump)?.scrollIntoView({ behavior: "smooth" }); }));
  document.querySelectorAll(".fold").forEach((b) => (b.onclick = () => { const box = b.closest(".filediff"); box.classList.toggle("folded"); b.textContent = box.classList.contains("folded") ? "▸" : "▾"; }));
}

async function pageBranches(name) {
  const repo = repoOf(name);
  loading();
  const [refs, settings] = await Promise.all([repo.view("refs"), repo.view("settings")]);
  live(name, () => route());
  const branches = refs.refs.filter((r) => r.name.startsWith("refs/heads/"));
  const rows = await Promise.all(branches.map(async (b) => ({
    ...b,
    commit: await repo.view("commit", { oid: b.oid }),
    ab: b.name === refs.head ? null : await repo.view("aheadBehind", { base: refs.head, head: b.name }),
  })));
  rows.sort((a, b) => (b.name === refs.head) - (a.name === refs.head) || Number(b.commit?.time || 0) - Number(a.commit?.time || 0));
  main().innerHTML = `${repoHeader(name, "branches", settings)}
    <h2>Branches</h2>
    <div class="box"><table class="list">${rows.map((b) => `<tr>
      <td>${icon("branch")} <a href="${link(name, "tree", enc(branchName(b.name)))}"><b>${esc(branchName(b.name))}</b></a>
        ${b.name === refs.head ? '<span class="pill">default</span>' : ""}${settings.protected.includes(b.name) ? `<span class="pill green">${icon("shield")} protected</span>` : ""}</td>
      <td class="muted small">${b.commit ? `${esc(b.commit.author)} · ${ago(b.commit.time)}` : ""}</td>
      <td>${b.ab ? `<span class="ab" title="${b.ab.behind} behind, ${b.ab.ahead} ahead of ${esc(branchName(refs.head))}"><span class="behind">${b.ab.behind}</span><span class="ahead">${b.ab.ahead}</span></span>` : ""}</td>
      <td class="right">${b.name === refs.head ? "" : `<a class="btn sm" href="${link(name, "compare")}?base=${enc(branchName(refs.head))}&head=${enc(branchName(b.name))}">Compare</a>
        <a class="btn sm" href="${link(name, "pulls", "new")}?head=${enc(branchName(b.name))}">New pull request</a>`}
        ${settings.canWrite && b.name !== refs.head && !settings.protected.includes(b.name) ? `<button class="btn sm danger" data-del="${esc(b.name)}" data-oid="${esc(b.oid)}">Delete</button>` : ""}</td></tr>`).join("")}</table></div>`;
  wireClone(name);
  document.querySelectorAll("[data-del]").forEach((btn) => (btn.onclick = async () => {
    if (!confirm(`Delete branch ${branchName(btn.dataset.del)}? Its commits stay in the packs.`)) return;
    const r = await repo.call("push", { packs: [], commits: [], updates: [{ name: btn.dataset.del, old: btn.dataset.oid, new: null, force: false }] });
    if (!r.ok) alert(r.refs.map((x) => `${x.name}: ${x.status}`).join("\n"));
    route();
  }));
}

async function pageTags(name) {
  const repo = repoOf(name);
  loading();
  const [refs, settings] = await Promise.all([repo.view("refs"), repo.view("settings")]);
  const tags = refs.refs.filter((r) => r.name.startsWith("refs/tags/"));
  main().innerHTML = `${repoHeader(name, "tags", settings)}<div id="progress-slot"></div><h2>Tags</h2>
    ${tags.length ? `<div class="box"><table class="list" id="taglist">${tags.map((t) => `<tr><td>${icon("tag")} <a href="${link(name, "tree", enc(branchName(t.name)))}"><b>${esc(branchName(t.name))}</b></a></td><td class="muted small" data-tag="${esc(t.oid)}">…</td><td class="right"><a class="mono btn sm" href="${link(name, "tree", enc(branchName(t.name)))}">${short(t.oid)}</a></td></tr>`).join("")}</table></div>` : `<div class="empty">No tags yet. <code>git tag -a v1.0 -m "…" &amp;&amp; git push origin v1.0</code></div>`}`;
  wireClone(name);
  if (!tags.length) return;
  const store = await withObjects(repo);
  for (const t of tags) {
    const el = $(`[data-tag="${t.oid}"]`);
    try {
      const o = await store.get(t.oid);
      const c = await store.commit(t.oid);
      el.innerHTML = `${o.type === "tag" ? "annotated · " : ""}${esc(c.subject)} · ${ago(c.author.time)}`;
    } catch (e) { el.textContent = e.message; }
  }
}

async function pageCompare(name, params) {
  const repo = repoOf(name);
  loading();
  const [refs, settings] = await Promise.all([repo.view("refs"), repo.view("settings")]);
  const base = params.get("base") || branchName(refs.head);
  const head = params.get("head") || base;
  const opts = (sel) => refs.refs.map((r) => `<option ${branchName(r.name) === sel ? "selected" : ""}>${esc(branchName(r.name))}</option>`).join("");
  main().innerHTML = `${repoHeader(name, "branches", settings)}<div id="progress-slot"></div>
    <h2>Compare changes</h2>
    <div class="toolbar"><label class="picker">base <select id="cmp-base">${opts(base)}</select></label><span>←</span>
      <label class="picker">compare <select id="cmp-head">${opts(head)}</select></label>
      <span class="grow"></span><a class="btn primary writes" href="${link(name, "pulls", "new")}?base=${enc(base)}&head=${enc(head)}">${icon("pr")} Create pull request</a></div>
    <div id="cmpbody"><div class="empty"><div class="spinner"></div></div></div>`;
  wireClone(name);
  const go = () => { location.hash = `${link(name, "compare")}?base=${enc($("#cmp-base").value)}&head=${enc($("#cmp-head").value)}`; };
  $("#cmp-base").onchange = go; $("#cmp-head").onchange = go;
  $("#cmpbody").innerHTML = await compareBody(name, repo, refs, base, head);
  wireDiffs();
}

async function compareBody(name, repo, refs, base, head, notes = null, commentable = false) {
  const b = await resolve(repo, refs, base), h = await resolve(repo, refs, head);
  if (!b || !h) return `<div class="empty">Unknown branch.</div>`;
  if (b.oid === h.oid) return `<div class="empty">${esc(base)} and ${esc(head)} are identical.</div>`;
  const [baseLog, headLog] = await Promise.all([repo.view("log", { start: b.oid, skip: 0, limit: 1000 }), repo.view("log", { start: h.oid, skip: 0, limit: 300 })]);
  const inBase = new Set(baseLog.map((c) => c.oid));
  const ahead = headLog.filter((c) => !inBase.has(c.oid));
  const store = await withObjects(repo);
  // The merge base: the newest commit of head's history that base also has.
  const mb = headLog.find((c) => inBase.has(c.oid));
  const fromTree = mb ? (await store.commit(mb.oid)).tree : null;
  const files = await Promise.all((await diffTrees(store, fromTree, (await store.commit(h.oid)).tree)).map((ch) => fileDiff(store, ch)));
  const adds = files.reduce((s, f) => s + f.adds, 0), dels = files.reduce((s, f) => s + f.dels, 0);
  return `<div class="box"><div class="boxhead">${icon("commit")} ${ahead.length} commit${ahead.length === 1 ? "" : "s"} on ${esc(head)} not on ${esc(base)}</div>
    <ul class="commits compact">${ahead.map((c) => `<li><div class="cmain"><a class="subject" href="${link(name, "commit", c.oid)}">${esc(c.subject)}</a> <span class="muted small">${esc(c.author)} · ${ago(c.time)}</span></div><a class="mono btn sm" href="${link(name, "commit", c.oid)}">${short(c.oid)}</a></li>`).join("")}</ul></div>
    ${diffSummary(files, adds, dels)}${files.map((f, i) => renderFileDiff(f, i, notes, commentable)).join("")}`;
}

async function pageActivity(name) {
  const repo = repoOf(name);
  loading();
  const [settings, pushes] = await Promise.all([repo.view("settings"), repo.view("activity", { limit: 100 })]);
  live(name, () => route());
  main().innerHTML = `${repoHeader(name, "activity", settings)}<h2>Activity <span class="pill green live">live</span></h2>
    <p class="muted small">Every push is one entry of the app's replicated log: all of its ref updates happened together, or none did.</p>
    ${pushes.length ? `<ul class="timeline">${pushes.map((p) => `<li><span class="avatar sm">${esc(p.pusher[0]?.toUpperCase())}</span>
      <div><b>${esc(p.pusher)}</b> ${describePush(p)}${p.verified ? ` <span class="pill green" title="Checked by the verifier before any ref moved">${icon("shield")} verified</span>` : ""}<div class="muted small">${ago(Number(p.ts) / 1000)} · push #${p.index + 1}</div>
      <div class="updates">${p.updates.map((u) => `<code class="mono small">${u.old ? short(u.old) : "∅"} → ${u.new ? `<a href="${link(name, "commit", u.new)}">${short(u.new)}</a>` : "∅"}</code>`).join(" ")}</div></div></li>`).join("")}</ul>` : `<div class="empty">No pushes yet.</div>`}`;
  wireClone(name);
}

async function pageInsights(name) {
  const repo = repoOf(name);
  loading();
  const [settings, refs] = await Promise.all([repo.view("settings"), repo.view("refs")]);
  const log = refs.refs.length ? await repo.view("log", { start: "HEAD", skip: 0, limit: 1000 }) : [];
  const weeks = 26, now = Date.now() / 1000, buckets = new Array(weeks).fill(0);
  const people = new Map();
  for (const c of log) {
    const w = Math.floor((now - Number(c.time)) / 604800);
    if (w < weeks) buckets[weeks - 1 - w] += 1;
    people.set(c.author, (people.get(c.author) || 0) + 1);
  }
  const max = Math.max(1, ...buckets), W = 640, H = 140, bw = W / weeks;
  const chart = `<svg viewBox="0 0 ${W} ${H + 18}" class="chart" role="img" aria-label="Commits per week">
    ${buckets.map((n, i) => `<rect x="${i * bw + 2}" y="${H - (n / max) * H}" width="${bw - 4}" height="${(n / max) * H || 1}" rx="2"><title>${n} commits</title></rect>`).join("")}
    <text x="0" y="${H + 14}">26 weeks ago</text><text x="${W}" y="${H + 14}" text-anchor="end">this week</text></svg>`;
  const top = [...people.entries()].sort((a, b) => b[1] - a[1]);
  main().innerHTML = `${repoHeader(name, "insights", settings)}<h2>Insights <span class="muted small">default branch, last ${log.length} commits</span></h2>
    <div class="grid2"><div class="box pad"><h4>Commits per week</h4>${chart}</div>
      <div class="box pad"><h4>Contributors</h4><ul class="people">${top.map(([p, n]) => `<li><span class="avatar sm">${esc(p[0]?.toUpperCase())}</span><b>${esc(p)}</b><span class="grow"></span><span class="muted">${n} commits</span><i style="width:${(100 * n) / top[0][1]}%"></i></li>`).join("") || '<li class="muted">No commits yet.</li>'}</ul></div></div>
    <div class="stats">${[["Commits indexed", settings.commits], ["Packs", settings.packs], ["Stored", bytes(settings.packBytes)], ["Manifest epoch", settings.epoch], ["Branches", refs.refs.filter((r) => r.name.startsWith("refs/heads/")).length], ["Tags", refs.refs.filter((r) => r.name.startsWith("refs/tags/")).length]].map(([k, v]) => `<div class="stat"><div class="v">${esc(v)}</div><div class="k muted small">${k}</div></div>`).join("")}</div>`;
  wireClone(name);
}

async function pageSettings(name) {
  const repo = repoOf(name);
  loading();
  const [settings, refs] = await Promise.all([repo.view("settings"), repo.view("refs")]);
  const branches = refs.refs.filter((r) => r.name.startsWith("refs/heads/")).map((r) => r.name);
  const dis = settings.canAdmin ? "" : "disabled";
  main().innerHTML = `${repoHeader(name, "settings", settings)}<h2>Settings</h2>
    ${settings.canAdmin ? "" : `<p class="note">Only the organization's admins change settings. You are <b>${esc(session.account)}</b>.</p>`}
    <div class="box pad settings">
      <h4>Default branch</h4><p class="muted small">What <code>HEAD</code> points at: the branch clones check out.</p>
      <div class="row"><select id="head" ${dis}>${branches.map((b) => `<option value="${esc(b)}" ${b === settings.head ? "selected" : ""}>${esc(branchName(b))}</option>`).join("")}</select><button class="btn" id="save-head" ${dis}>Save</button></div>
      <h4>Protected branches</h4><p class="muted small">No force-push and no delete. Enforced in the app's log, so every replica agrees.</p>
      <ul class="toggles">${branches.map((b) => `<li><label><input type="checkbox" data-protect="${esc(b)}" ${settings.protected.includes(b) ? "checked" : ""} ${dis}> ${esc(branchName(b))}</label></li>`).join("")}</ul>
      <h4>Who can push</h4><p class="muted small">Admins always can. Leave empty to let every member of the organization push.</p>
      <div class="row"><input id="writers" value="${esc(settings.writers.join(", "))}" placeholder="every member" ${dis}><button class="btn" id="save-writers" ${dis}>Save</button></div>
      <h4>Visibility</h4><p class="muted small">Who may read the repository. Writing always needs a writer of the organization.</p>
      <div class="row"><select id="visibility" ${dis}>${[["private", "Private: the organization's members"], ["internal", "Internal: any signed-in account on the cluster"], ["public", "Public: anyone with a public link, signed out"]].map(([v, l]) => `<option value="${v}" ${settings.visibility === v ? "selected" : ""}>${l}</option>`).join("")}</select><button class="btn" id="save-visibility" ${dis}>Save</button></div>
      ${settings.visibility === "internal" ? `<p class="small muted">On a cluster the instance must also admit accounts outside the organization: <code>meroctl instance access APP --grant org --grant anyone</code>.</p>` : ""}
      ${settings.visibility === "public" ? `<div class="row"><button class="btn" id="make-link" ${dis}>${icon("globe")} Create a public link</button><span class="muted small">Anyone holding the link reads, signed out. On a cluster making one asks for your passkey.</span></div><div id="link-out"></div>` : ""}
      <h4>Required approvals</h4><p class="muted small">Approvals a pull request needs before it can be merged. An outstanding "changes requested" review also blocks the merge.</p>
      <div class="row"><input id="approvals" type="number" min="0" max="10" value="${settings.requiredApprovals}" style="max-width:90px;flex:none" ${dis}><button class="btn" id="save-approvals" ${dis}>Save</button></div>
      <h4>Push verification</h4><p class="muted small">With verification on, a push's packs are also uploaded as sealed files, and a verifier checks them before any ref moves. On a cluster the verifier is a compute run on an attested job node. It recomputes every object id, checks that nothing the push refers to is missing, and applies the size limit. Commit metadata then comes from the verifier, not the pusher.</p>
      <div class="row"><select id="verify" ${dis}>${[["off", "Off: trust writers"], ["compute", "Compute run on a job node"], ["external", "External verifier (devserver)"]].map(([v, l]) => `<option value="${v}" ${settings.verification === v ? "selected" : ""}>${l}</option>`).join("")}</select><button class="btn" id="save-verify" ${dis}>Save</button></div>
      ${settings.verification !== "off" ? `<p class="small">${settings.verifiedBaseline ? `${icon("shield")} Every object in this repository has been verified.` : `No verified baseline yet: ${settings.packs ? "run <code>git mero compact</code> once before pushing." : "the first push sets it."}`}</p>` : ""}
      <h4>Storage</h4>
      <p class="small">${settings.packs} packs, ${bytes(settings.packBytes)}, manifest epoch ${settings.epoch}. Compaction repacks every reachable object into one pack and drops the rest; run it from a clone:</p>
      <pre class="cmd">git mero compact</pre>
    </div>`;
  wireClone(name);
  const act = async (fn) => { try { await fn(); route(); } catch (e) { alert(e.message); } };
  $("#save-head").onclick = () => act(() => repo.call("setHead", { name: $("#head").value }));
  $("#save-visibility").onclick = () => act(() => repo.call("setVisibility", { visibility: $("#visibility").value }));
  $("#make-link") && ($("#make-link").onclick = async () => {
    try {
      const { link, token } = await repo.createPublicLink();
      const page = `${location.origin}/#/r/${enc(name)}?link=${token}`;
      $("#link-out").innerHTML = `<div class="box pad small"><p><b>Share this link</b> (the token is shown only once):</p>
        <pre class="cmd">${esc(page)}</pre><p>To clone with git:</p><pre class="cmd">git clone "mero://${esc(location.host)}/${esc(name)}?link=${esc(token)}"</pre>
        <p class="muted">Link key <code>${esc(link.slice(0, 16))}…</code>: the cluster keeps only this, never the token.</p></div>`;
    } catch (e) { alert(e.message); }
  });
  $("#save-approvals").onclick = () => act(() => repo.call("setRequiredApprovals", { count: Number($("#approvals").value) }));
  $("#save-verify").onclick = () => act(() => repo.call("setVerification", { mode: $("#verify").value, maxObjectBytes: null }));
  $("#save-writers").onclick = () => act(() => repo.call("setWriters", { accounts: $("#writers").value.split(/[\s,]+/).filter(Boolean) }));
  document.querySelectorAll("[data-protect]").forEach((cb) => (cb.onchange = () => act(() => repo.call("setProtected", { name: cb.dataset.protect, protected: cb.checked }))));
}

// ------------------------------------------------------------------ pull requests

async function pagePulls(name, params) {
  const repo = repoOf(name);
  loading();
  const [settings, prs] = await Promise.all([repo.view("settings"), repo.view("pulls", { state: params.get("state") || "open" })]);
  live(name, () => route());
  const st = params.get("state") || "open";
  main().innerHTML = `${repoHeader(name, "pulls", settings)}
    <div class="toolbar"><h2 class="inline">Pull requests</h2><span class="grow"></span>
      <a class="btn ${st === "open" ? "on" : ""}" href="${link(name, "pulls")}?state=open">Open</a><a class="btn ${st === "merged" ? "on" : ""}" href="${link(name, "pulls")}?state=merged">Merged</a><a class="btn ${st === "closed" ? "on" : ""}" href="${link(name, "pulls")}?state=closed">Closed</a>
      <a class="btn primary writes" href="${link(name, "pulls", "new")}">${icon("pr")} New pull request</a></div>
    ${prs.length ? `<div class="box"><ul class="prs">${prs.map((p) => `<li>${icon("pr", `pr-${p.state}`)}<div><a class="subject" href="${link(name, "pull", p.number)}">${esc(p.title)}</a>
      <div class="muted small">#${p.number} by <b>${esc(p.author)}</b> · ${esc(branchName(p.head))} → ${esc(branchName(p.base))} · ${ago(Number(p.created) / 1000)}
      ${p.approvals ? ` · <span class="green">${icon("check")} ${p.approvals} approval${p.approvals > 1 ? "s" : ""}</span>` : ""} · ${p.comments} comment${p.comments === 1 ? "" : "s"}</div></div></li>`).join("")}</ul></div>`
      : `<div class="empty">No ${st} pull requests.</div>`}`;
  wireClone(name);
}

async function pageNewPull(name, params) {
  const repo = repoOf(name);
  loading();
  const [settings, refs] = await Promise.all([repo.view("settings"), repo.view("refs")]);
  const branches = refs.refs.filter((r) => r.name.startsWith("refs/heads/"));
  const base = params.get("base") || branchName(refs.head);
  const head = params.get("head") || branchName((branches.find((b) => b.name !== refs.head) || branches[0])?.name || "");
  const opts = (sel) => branches.map((r) => `<option ${branchName(r.name) === sel ? "selected" : ""}>${esc(branchName(r.name))}</option>`).join("");
  const firstAhead = (await repo.view("log", { start: head, skip: 0, limit: 1 }))[0];
  main().innerHTML = `${repoHeader(name, "pulls", settings)}<div id="progress-slot"></div><h2>Open a pull request</h2>
    <div class="toolbar"><label class="picker">base <select id="pr-base">${opts(base)}</select></label><span>←</span><label class="picker">compare <select id="pr-head">${opts(head)}</select></label></div>
    <div class="box pad"><input id="pr-title" class="title" placeholder="Title" value="${esc(firstAhead?.subject || "")}"><textarea id="pr-body" rows="6" placeholder="Describe the change (Markdown)"></textarea>
      <div class="row"><span class="grow"></span><button class="btn primary" id="pr-open">Create pull request</button></div></div>
    <div id="cmpbody"><div class="empty"><div class="spinner"></div></div></div>`;
  wireClone(name);
  const go = () => { location.hash = `${link(name, "pulls", "new")}?base=${enc($("#pr-base").value)}&head=${enc($("#pr-head").value)}`; };
  $("#pr-base").onchange = go; $("#pr-head").onchange = go;
  $("#pr-open").onclick = async () => {
    try {
      const n = await repo.call("openPull", { title: $("#pr-title").value, body: $("#pr-body").value, base: `refs/heads/${$("#pr-base").value}`, head: `refs/heads/${$("#pr-head").value}` });
      location.hash = link(name, "pull", n);
    } catch (e) { alert(e.message); }
  };
  $("#cmpbody").innerHTML = await compareBody(name, repo, refs, base, head);
  wireDiffs();
}

async function pagePull(name, number, tab) {
  const repo = repoOf(name);
  loading();
  const [settings, refs, pr] = await Promise.all([repo.view("settings"), repo.view("refs"), repo.view("pull", { number: Number(number) })]);
  if (!pr) throw new Error(`no pull request #${number}`);
  live(name, () => route());
  const headRef = refs.refs.find((r) => r.name === pr.head), baseRef = refs.refs.find((r) => r.name === pr.base);
  const ab = headRef && baseRef ? await repo.view("aheadBehind", { base: pr.base, head: pr.head }) : null;
  const approvals = Object.values(pr.reviews).filter((v) => v === "approve").length;
  const changes = Object.values(pr.reviews).includes("changes");
  const reviewOk = !changes && approvals >= settings.requiredApprovals;
  const canMerge = pr.state === "open" && settings.canWrite && ab && ab.behind === 0 && ab.ahead > 0 && reviewOk;
  const stateLabel = { open: "Open", merged: "Merged", closed: "Closed" }[pr.state];
  main().innerHTML = `${repoHeader(name, "pulls", settings)}<div id="progress-slot"></div>
    <div class="prhead"><h2>${esc(pr.title)} <span class="muted">#${pr.number}</span></h2>
      <div><span class="state state-${pr.state}">${icon("pr")} ${stateLabel}</span> <b>${esc(pr.author)}</b> ${pr.state === "merged" ? "merged" : "wants to merge"} <code>${esc(branchName(pr.head))}</code> into <code>${esc(branchName(pr.base))}</code>
      ${ab ? `<span class="muted small">· ${ab.ahead} commit${ab.ahead === 1 ? "" : "s"} ahead, ${ab.behind} behind</span>` : ""}</div></div>
    <nav class="tabs sub"><a href="${link(name, "pull", number)}" class="${tab !== "files" ? "on" : ""}">Conversation</a><a href="${link(name, "pull", number, "files")}" class="${tab === "files" ? "on" : ""}">Files changed</a></nav>
    <div id="prbody"></div>`;
  wireClone(name);
  if (tab === "files") {
    const notes = {};
    for (const e of pr.events) if (e.path && e.line) ((notes[e.path] ||= {})[e.line] ||= []).push(e);
    $("#prbody").innerHTML = headRef && baseRef ? await compareBody(name, repo, refs, branchName(pr.base), branchName(pr.head), notes, true) : `<div class="empty">A branch of this pull request no longer exists.</div>`;
    wireDiffs();
    document.querySelectorAll("td.cmt").forEach((td) => (td.onclick = () => {
      if (td.closest("tr").nextElementSibling?.classList.contains("composer")) return;
      const row = document.createElement("tr");
      row.className = "composer";
      row.innerHTML = `<td colspan="3"><div class="inline-note"><textarea rows="3" placeholder="Comment on line ${td.dataset.line} of ${esc(td.dataset.path)}"></textarea>
        <div class="row"><span class="grow"></span><button class="btn sm cancel">Cancel</button><button class="btn sm primary send">Comment</button></div></div></td>`;
      td.closest("tr").after(row);
      $("textarea", row).focus();
      $(".cancel", row).onclick = () => row.remove();
      $(".send", row).onclick = async () => {
        try {
          await repo.call("commentPull", { number: pr.number, kind: "comment", body: $("textarea", row).value, path: td.dataset.path, line: Number(td.dataset.line) });
          route();
        } catch (e) { alert(e.message); }
      };
    }));
    return;
  }
  const timeline = [{ who: pr.author, ts: pr.created, kind: "opened", body: pr.body }, ...pr.events];
  $("#prbody").innerHTML = `<div class="layout"><div class="primary">
    <ul class="conv">${timeline.map((e) => `<li class="ev-${e.kind}"><span class="avatar sm">${esc(e.who[0]?.toUpperCase())}</span><div class="bubble">
      <div class="bhead"><b>${esc(e.who)}</b> <span class="muted">${{ opened: "opened this", comment: "commented", approve: `${icon("check", "green")} approved these changes`, changes: "requested changes", merged: "merged this", closed: "closed this", reopened: "reopened this" }[e.kind] || e.kind} · ${ago(Number(e.ts) / 1000)}</span></div>
      ${e.path ? `<div class="small muted notepath">on <a href="${link(name, "pull", number, "files")}"><code>${esc(e.path)}</code> line ${e.line}</a></div>` : ""}
      ${e.body ? `<div class="markdown">${markdown(e.body)}</div>` : ""}</div></li>`).join("")}</ul>
    ${pr.state === "open" && !session.visitor ? `<div class="mergebox ${canMerge ? "ok" : ""}">
      ${ab && ab.behind > 0 ? `<b>${esc(branchName(pr.base))} has moved on.</b> <span class="muted">Rebase or merge ${esc(branchName(pr.base))} into ${esc(branchName(pr.head))} locally and push; only fast-forward merges happen in the browser.</span>`
        : !reviewOk ? `<b>${changes ? "Changes were requested." : `${approvals} of ${settings.requiredApprovals} required approvals.`}</b> <span class="muted">The repository's settings require ${settings.requiredApprovals} approval${settings.requiredApprovals === 1 ? "" : "s"} and no outstanding change request.</span>`
        : canMerge ? `<b>Ready to merge.</b> <span class="muted">A fast-forward: the app moves ${esc(branchName(pr.base))} to ${short(headRef.oid)} with a compare-and-swap. No new objects, so nothing is written but the ref.</span>`
        : `<span class="muted">${settings.canWrite ? "Nothing to merge." : "You cannot push to this repository."}</span>`}
      <div class="row"><span class="grow"></span>${canMerge ? `<button class="btn primary" id="merge">Fast-forward merge</button>` : ""}<button class="btn" id="close">Close</button></div></div>` : pr.state === "closed" ? `<div class="row"><button class="btn" id="reopen">Reopen</button></div>` : ""}
    <div class="box pad writes"><textarea id="comment" rows="4" placeholder="Leave a comment (Markdown)"></textarea>
      <div class="row"><span class="grow"></span>${pr.state === "open" && pr.author !== session.account ? `<button class="btn" id="changes">Request changes</button><button class="btn" id="approve">${icon("check")} Approve</button>` : ""}<button class="btn primary" id="send">Comment</button></div></div>
    </div><aside class="side"><div class="sidebox"><h4>Reviews</h4>${Object.keys(pr.reviews).length ? `<ul class="facts small">${Object.entries(pr.reviews).map(([who, v]) => `<li><b>${esc(who)}</b> ${v === "approve" ? `<span class="green">${icon("check")} approved</span>` : '<span class="del">requested changes</span>'}</li>`).join("")}</ul>` : '<p class="muted small">No reviews yet.</p>'}</div>
    <div class="sidebox"><h4>Branches</h4><p class="small"><code>${esc(branchName(pr.head))}</code> ${headRef ? short(headRef.oid) : "(deleted)"}<br><code>${esc(branchName(pr.base))}</code> ${baseRef ? short(baseRef.oid) : "(deleted)"}</p></div></aside></div>`;
  const act = async (fn) => { try { await fn(); route(); } catch (e) { alert(e.message); } };
  const say = (kind) => act(() => repo.call("commentPull", { number: pr.number, kind, body: $("#comment").value }));
  $("#send").onclick = () => say("comment");
  $("#approve") && ($("#approve").onclick = () => say("approve"));
  $("#changes") && ($("#changes").onclick = () => say("changes"));
  $("#merge") && ($("#merge").onclick = () => act(async () => {
    const r = await repo.call("mergePull", { number: pr.number, expectedBase: baseRef.oid, expectedHead: headRef.oid });
    if (r !== "merged") alert(`Not merged: ${r}`);
  }));
  $("#close") && ($("#close").onclick = () => act(() => repo.call("setPullState", { number: pr.number, state: "closed" })));
  $("#reopen") && ($("#reopen").onclick = () => act(() => repo.call("setPullState", { number: pr.number, state: "open" })));
}


// ------------------------------------------------------------------ issues

const labelPills = (name, labels) => labels.map((l) => `<a class="label" style="--h:${hue(l)}" href="${link(name, "issues")}?label=${enc(l)}">${esc(l)}</a>`).join(" ");
function hue(s) { let h = 0; for (const c of s) h = (h * 31 + c.charCodeAt(0)) % 360; return h; }

async function pageIssues(name, params) {
  const repo = repoOf(name);
  loading();
  const st = params.get("state") || "open", label = params.get("label");
  const [settings, issues] = await Promise.all([repo.view("settings"), repo.view("issues", { state: st, label: label || null })]);
  live(name, () => route());
  const q = (k, v) => { const p = new URLSearchParams(params); p.set(k, v); return `${link(name, "issues")}?${p}`; };
  main().innerHTML = `${repoHeader(name, "issues", settings)}
    <div class="toolbar"><h2 class="inline">Issues${label ? ` labelled ${labelPills(name, [label])} <a class="small" href="${link(name, "issues")}?state=${st}">clear</a>` : ""}</h2><span class="grow"></span>
      <a class="btn ${st === "open" ? "on" : ""}" href="${q("state", "open")}">Open</a><a class="btn ${st === "closed" ? "on" : ""}" href="${q("state", "closed")}">Closed</a>
      <a class="btn primary writes" href="${link(name, "issues", "new")}">${icon("issue")} New issue</a></div>
    ${issues.length ? `<div class="box"><ul class="prs">${issues.map((i) => `<li>${icon("issue", `pr-${i.state === "open" ? "open" : "merged"}`)}<div class="grow"><a class="subject" href="${link(name, "issue", i.number)}">${esc(i.title)}</a> ${labelPills(name, i.labels)}
      <div class="muted small">#${i.number} opened ${ago(Number(i.created) / 1000)} by <b>${esc(i.author)}</b>${i.assignee ? ` · assigned to <b>${esc(i.assignee)}</b>` : ""}</div></div>
      ${i.comments ? `<span class="muted small">💬 ${i.comments}</span>` : ""}</li>`).join("")}</ul></div>`
      : `<div class="empty">No ${st} issues${label ? ` labelled ${esc(label)}` : ""}.</div>`}`;
  wireClone(name);
}

async function pageNewIssue(name) {
  const repo = repoOf(name);
  loading();
  const settings = await repo.view("settings");
  main().innerHTML = `${repoHeader(name, "issues", settings)}<h2>New issue</h2>
    <div class="box pad"><input id="is-title" class="title" placeholder="Title"><textarea id="is-body" rows="8" placeholder="Describe it (Markdown)"></textarea>
      <div class="row"><input id="is-labels" placeholder="Labels, comma separated (bug, docs)"><button class="btn primary" id="is-open">Submit issue</button></div></div>`;
  wireClone(name);
  $("#is-open").onclick = async () => {
    try {
      const n = await repo.call("openIssue", { title: $("#is-title").value, body: $("#is-body").value, labels: $("#is-labels").value.split(",").map((l) => l.trim()).filter(Boolean) });
      location.hash = link(name, "issue", n);
    } catch (e) { alert(e.message); }
  };
}

async function pageIssue(name, number) {
  const repo = repoOf(name);
  loading();
  const [settings, issue] = await Promise.all([repo.view("settings"), repo.view("issue", { number: Number(number) })]);
  if (!issue) throw new Error(`no issue #${number}`);
  live(name, () => route());
  const mine = issue.author === session.account, may = mine || settings.canWrite;
  const verb = { opened: "opened this", comment: "commented", closed: "closed this", reopened: "reopened this", labeled: "set the labels", assigned: "changed the assignee" };
  const commitLink = (body) => esc(body).replace(/\b([0-9a-f]{40}|[0-9a-f]{64})\b/g, (m) => `<a class="mono" href="${link(name, "commit", m)}">${short(m)}</a>`);
  const timeline = [{ who: issue.author, ts: issue.created, kind: "opened", body: issue.body }, ...issue.events];
  main().innerHTML = `${repoHeader(name, "issues", settings)}
    <div class="prhead"><h2>${esc(issue.title)} <span class="muted">#${issue.number}</span></h2>
      <div><span class="state state-${issue.state === "open" ? "open" : "merged"}">${icon("issue")} ${issue.state === "open" ? "Open" : "Closed"}</span> <b>${esc(issue.author)}</b> opened this ${ago(Number(issue.created) / 1000)}</div></div>
    <div class="layout"><div class="primary">
      <ul class="conv">${timeline.map((e) => `<li class="ev-${e.kind === "comment" || e.kind === "opened" ? "comment" : "closed"}"><span class="avatar sm">${esc(e.who[0]?.toUpperCase())}</span><div class="bubble">
        <div class="bhead"><b>${esc(e.who)}</b> <span class="muted">${verb[e.kind] || e.kind} · ${ago(Number(e.ts) / 1000)}</span>${e.kind === "labeled" || e.kind === "assigned" ? ` <span class="small">${esc(e.body) || "none"}</span>` : ""}</div>
        ${e.kind === "comment" || e.kind === "opened" ? (e.body ? `<div class="markdown">${markdown(e.body)}</div>` : "") : e.kind === "closed" && e.body ? `<div class="small muted pad8">${commitLink(e.body)}</div>` : ""}</div></li>`).join("")}</ul>
      <div class="box pad writes"><textarea id="comment" rows="4" placeholder="Leave a comment (Markdown)"></textarea>
        <div class="row"><span class="grow"></span>${may ? `<button class="btn" id="toggle">${issue.state === "open" ? "Close issue" : "Reopen"}</button>` : ""}<button class="btn primary" id="send">Comment</button></div></div>
      <p class="muted small">A commit whose message says <code>fixes #${issue.number}</code> closes this issue when it reaches the default branch.</p>
    </div><aside class="side">
      <div class="sidebox"><h4>Labels</h4><div>${labelPills(name, issue.labels) || '<span class="muted small">None</span>'}</div>
        ${may ? `<div class="row"><input id="labels" value="${esc(issue.labels.join(", "))}"><button class="btn sm" id="save-labels">Save</button></div>` : ""}</div>
      <div class="sidebox"><h4>Assignee</h4><div class="small">${issue.assignee ? `<b>${esc(issue.assignee)}</b>` : '<span class="muted">No one</span>'}</div>
        ${settings.canWrite ? `<div class="row"><select id="assignee"><option value="">No one</option>${dev.accounts.map((a) => `<option ${a.account === issue.assignee ? "selected" : ""}>${esc(a.account)}</option>`).join("")}</select><button class="btn sm" id="save-assignee">Save</button></div>` : ""}</div>
    </aside></div>`;
  wireClone(name);
  const act = async (fn) => { try { await fn(); route(); } catch (e) { alert(e.message); } };
  $("#send").onclick = () => act(() => repo.call("commentIssue", { number: issue.number, body: $("#comment").value }));
  $("#toggle") && ($("#toggle").onclick = () => act(() => repo.call("setIssueState", { number: issue.number, state: issue.state === "open" ? "closed" : "open" })));
  $("#save-labels") && ($("#save-labels").onclick = () => act(() => repo.call("setIssueLabels", { number: issue.number, labels: $("#labels").value.split(",").map((l) => l.trim()).filter(Boolean) })));
  $("#save-assignee") && ($("#save-assignee").onclick = () => act(() => repo.call("assignIssue", { number: issue.number, assignee: $("#assignee").value || null })));
}

// ------------------------------------------------------------------ blame

/** Who last changed each line: walks first-parent history, carrying unchanged lines back. */
async function blame(store, tipOid, path, limit = 400) {
  const parts = path.split("/");
  const read = async (commit) => {
    const e = await store.entryAt(commit.tree, parts);
    if (!e || e.mode.startsWith("4")) return null;
    return text((await store.get(e.oid)).data).replace(/\n$/, "").split("\n");
  };
  let c = await store.commit(tipOid);
  const lines = await read(c);
  const owner = new Array(lines.length).fill(null);
  let at = lines.map((_, i) => i); // for each current line: its index in c's version, or -1 once owned
  let cur = lines;
  for (let step = 0; step < limit && at.some((x) => x >= 0); step++) {
    const parent = c.parents[0] ? await store.commit(c.parents[0]).catch(() => null) : null;
    const prev = parent ? await read(parent) : null;
    if (!prev) { at.forEach((x, i) => { if (x >= 0) owner[i] = c; }); break; }
    const back = new Map(); // line index in c -> line index in parent
    if (prev.join("\n") === cur.join("\n")) cur.forEach((_, i) => back.set(i, i));
    else for (const op of diffLines(prev, cur)) if (op.op === " ") back.set(op.b - 1, op.a - 1);
    at = at.map((x, i) => {
      if (x < 0) return x;
      if (back.has(x)) return back.get(x);
      owner[i] = c;
      return -1;
    });
    c = parent; cur = prev;
  }
  at.forEach((x, i) => { if (x >= 0) owner[i] = c; });
  return { lines, owner };
}

async function pageBlame(name, refArg, path) {
  const repo = repoOf(name);
  loading();
  const [refs, settings] = await Promise.all([repo.view("refs"), repo.view("settings")]);
  const ref = await resolve(repo, refs, refArg);
  if (!ref) throw new Error(`no branch, tag or commit named ${refArg}`);
  main().innerHTML = `${repoHeader(name, "code", settings)}<div id="progress-slot"></div>
    <div class="toolbar">${crumbs(name, branchName(ref.name), path)}<span class="grow"></span><a class="btn sm" href="${link(name, "blob", enc(branchName(ref.name)), path)}">Code</a></div>
    <div id="blame"><div class="empty"><div class="spinner"></div>Walking history…</div></div>`;
  wireClone(name);
  const store = await withObjects(repo);
  const { lines, owner } = await blame(store, ref.oid, path);
  const ext = extOf(path);
  const colors = new Map();
  let prev = null;
  $("#blame").innerHTML = `<div class="box"><table class="code blame">${lines.map((l, i) => {
    const c = owner[i];
    if (!colors.has(c.oid)) colors.set(c.oid, colors.size % 2);
    const first = c.oid !== prev; prev = c.oid;
    return `<tr class="${first ? "bstart" : ""} b${colors.get(c.oid)}"><td class="who" title="${esc(c.message)}">${first ? `<span class="muted">${ago(c.author.time).replace(" ago", "")}</span> <b>${esc(c.author.name)}</b> <a href="${link(name, "commit", c.oid)}">${esc(c.subject)}</a>` : ""}</td>
      <td class="ln">${i + 1}</td><td class="lc">${highlight(l, ext) || " "}</td></tr>`;
  }).join("")}</table></div>`;
}

// ------------------------------------------------------------------ code search

async function pageSearch(name, params) {
  const repo = repoOf(name);
  loading();
  const [refs, settings] = await Promise.all([repo.view("refs"), repo.view("settings")]);
  const q = params.get("q") || "";
  const ref = await resolve(repo, refs, params.get("ref") || "HEAD");
  main().innerHTML = `${repoHeader(name, "code", settings)}<div id="progress-slot"></div>
    <div class="toolbar"><form class="search wide" id="code-search"><input name="q" value="${esc(q)}" placeholder="Search code" aria-label="Search code"></form>
      <span class="muted small">on <code>${esc(branchName(ref?.name || ""))}</code> · searched in this browser, nothing leaves it</span></div>
    <div id="results"><div class="empty"><div class="spinner"></div></div></div>`;
  wireClone(name);
  $("#code-search").onsubmit = (e) => { e.preventDefault(); location.hash = `${link(name, "search")}?ref=${enc(branchName(ref.name))}&q=${enc(new FormData(e.target).get("q"))}`; };
  if (!ref || !q) { $("#results").innerHTML = ""; return; }
  const store = await withObjects(repo);
  const files = await store.walk((await store.commit(ref.oid)).tree, "", [], 5000);
  const needle = q.toLowerCase();
  const hits = [];
  let total = 0;
  for (const f of files) {
    const nameHit = f.path.toLowerCase().includes(needle);
    const o = await store.get(f.oid).catch(() => null);
    const lines = o && !isBinary(o.data) ? text(o.data).split("\n") : [];
    const matches = [];
    lines.forEach((l, i) => { if (l.toLowerCase().includes(needle)) matches.push(i); });
    if (nameHit || matches.length) { hits.push({ f, lines, matches }); total += matches.length; }
    if (hits.length >= 200) break;
  }
  const mark = (s) => { const i = s.toLowerCase().indexOf(needle); return i < 0 ? esc(s) : `${esc(s.slice(0, i))}<mark>${esc(s.slice(i, i + q.length))}</mark>${esc(s.slice(i + q.length))}`; };
  const shown = enc(branchName(ref.name));
  $("#results").innerHTML = `<p class="muted small">${hits.length} file${hits.length === 1 ? "" : "s"}, ${total} matching line${total === 1 ? "" : "s"}</p>` + hits.map(({ f, lines, matches }) => `
    <div class="box"><div class="boxhead">${icon("file")} <a href="${link(name, "blob", shown, f.path)}"><b class="mono">${mark(f.path)}</b></a><span class="grow"></span><span class="muted small">${matches.length} match${matches.length === 1 ? "" : "es"}</span></div>
    ${matches.length ? `<table class="code">${matches.slice(0, 8).map((i) => `<tr><td class="ln"><a href="${link(name, "blob", shown, f.path)}">${i + 1}</a></td><td class="lc">${mark(lines[i])}</td></tr>`).join("")}</table>` : ""}</div>`).join("") || `<div class="empty">Nothing matches <code>${esc(q)}</code>.</div>`;
}

// ------------------------------------------------------------------ router

async function route() {
  const raw = location.hash.replace(/^#\/?/, "");
  const [pathPart, query = ""] = raw.split("?");
  const params = new URLSearchParams(query);
  const parts = pathPart.split("/").filter(Boolean).map(decodeURIComponent);
  window.scrollTo(0, 0);
  try {
    if (parts[0] !== "r" || !parts[1]) return await pageHome();
    const [, name, page, ...rest] = parts;
    if (params.get("link")) {
      // Opened a shared public link: keep it, read signed out, and drop it from the address.
      session.setLink(name, params.get("link"));
      session.account = "visitor";
      renderShell();
      params.delete("link");
      history.replaceState(null, "", `#/${parts.map(enc).join("/")}${params.toString() ? `?${params}` : ""}`);
    }
    document.title = `${name} · mero git`;
    switch (page) {
      case undefined: case "": return await pageCode(name, "HEAD", "", false);
      case "tree": return await pageCode(name, rest[0], rest.slice(1).join("/"), false);
      case "blob": return await pageCode(name, rest[0], rest.slice(1).join("/"), true);
      case "commits": return await pageCommits(name, rest[0] || "HEAD", "");
      case "history": return await pageCommits(name, rest[0], rest.slice(1).join("/"));
      case "commit": return await pageCommit(name, rest[0]);
      case "branches": return await pageBranches(name);
      case "tags": return await pageTags(name);
      case "compare": return await pageCompare(name, params);
      case "activity": return await pageActivity(name);
      case "insights": return await pageInsights(name);
      case "settings": return await pageSettings(name);
      case "pulls": return rest[0] === "new" ? await pageNewPull(name, params) : await pagePulls(name, params);
      case "pull": return await pagePull(name, rest[0], rest[1]);
      case "issues": return rest[0] === "new" ? await pageNewIssue(name) : await pageIssues(name, params);
      case "issue": return await pageIssue(name, rest[0]);
      case "blame": return await pageBlame(name, rest[0], rest.slice(1).join("/"));
      case "search": return await pageSearch(name, params);
      default: return await pageHome();
    }
  } catch (e) { fail(e); }
}

window.addEventListener("hashchange", route);
document.addEventListener("click", (e) => {
  const a = e.target.closest("a[data-line]");
  if (a) { e.preventDefault(); document.querySelectorAll("tr.hl").forEach((r) => r.classList.remove("hl")); document.getElementById(`L${a.dataset.line}`)?.classList.add("hl"); }
});

(async () => {
  try { dev = await devInfo(); } catch (e) { console.error(e); }
  renderShell();
  route();
})();
