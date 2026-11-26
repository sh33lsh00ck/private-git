// The node's routes, as the browser calls them.
//
// On a cluster this layer is mero-js: it verifies the node's attestation, signs in with the
// person's passkey and seals every request. Against the devserver it is plain fetch with a
// development account in `Authorization: Bearer <account>`.

import { ObjectStore } from "./git.js";

const store = {
  get(k) { try { return localStorage.getItem(k); } catch { return null; } },
  set(k, v) { try { localStorage.setItem(k, v); } catch { /* private mode */ } },
};

/** The development account, or "visitor": signed out, reading through a repository's public link. */
export const session = {
  get account() { return store.get("mero.account") || "bob"; },
  set account(a) { store.set("mero.account", a); },
  get visitor() { return this.account === "visitor"; },
  link(app) { return store.get(`mero.link.${app}`); },
  setLink(app, token) { store.set(`mero.link.${app}`, token); },
};

// ---- visitors: `Authorization: Bearer vis1.<token>.<key>.<at>.<signature>`, as a node checks it

const hexOf = (b) => Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
const unb64u = (s) => Uint8Array.from(atob(s.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (s.length % 4)) % 4)), (c) => c.charCodeAt(0));
const PKCS8_ED25519 = [0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];

/** An Ed25519 key from its 32-byte seed: { key (for signing), pub (hex) }. */
async function edKey(seed) {
  const key = await crypto.subtle.importKey("pkcs8", new Uint8Array([...PKCS8_ED25519, ...seed]), { name: "Ed25519" }, true, ["sign"]);
  const { x } = await crypto.subtle.exportKey("jwk", key);
  return { key, pub: hexOf(unb64u(x)) };
}

let visitorKey = null;
async function visitorCredential(token) {
  if (!visitorKey) {
    let seed = store.get("mero.visitor.seed");
    if (!seed) { seed = hexOf(crypto.getRandomValues(new Uint8Array(32))); store.set("mero.visitor.seed", seed); }
    visitorKey = await edKey(Uint8Array.from(seed.match(/../g), (h) => parseInt(h, 16)));
  }
  const linkSeed = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(`calimero.public-link.v1\0${token}`)));
  const link = (await edKey(linkSeed)).pub;
  const at = Math.floor(Date.now() / 1000);
  const msg = new TextEncoder().encode(`calimero.visitor.v1\0${link}\0${visitorKey.pub}\0${at}`);
  const sig = new Uint8Array(await crypto.subtle.sign({ name: "Ed25519" }, visitorKey.key, msg));
  return `vis1.${token}.${visitorKey.pub}.${at}.${hexOf(sig)}`;
}

export class ApiError extends Error {
  constructor(status, body) {
    const code = body?.details?.code || body?.error || String(status);
    super(`${code}${body?.message ? ": " + body.message : ""}`);
    this.status = status;
    this.code = code;
  }
}

async function request(path, init = {}, app = null) {
  let auth = `Bearer ${session.account}`;
  if (session.visitor) {
    const token = app && session.link(app);
    if (!token) throw new ApiError(401, { error: "NO_PUBLIC_LINK", message: "visitors need this repository's public link: open the link someone shared" });
    auth = `Bearer ${await visitorCredential(token)}`;
  }
  const headers = { Authorization: auth, ...(init.headers || {}) };
  const resp = await fetch(path, { ...init, headers });
  if (!resp.ok) {
    let body = null;
    try { body = await resp.json(); } catch { /* not JSON */ }
    throw new ApiError(resp.status, body);
  }
  return resp;
}

export async function devInfo() {
  const [repos, accounts] = await Promise.all([
    fetch("/dev/repos").then((r) => r.json()),
    fetch("/dev/accounts").then((r) => r.json()),
  ]);
  return { repos: repos.repos, accounts: accounts.accounts };
}

export class Repo {
  constructor(app) {
    this.app = app;
    this.objects = null;
    this.loading = null;
  }

  async view(method, args = {}) {
    const r = await request(`/apps/${this.app}/views`, {
      method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ method, args }),
    }, this.app);
    return (await r.json()).result;
  }

  async call(method, args = {}) {
    const r = await request(`/apps/${this.app}/intents`, {
      method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ method, args }),
    }, this.app);
    return (await r.json()).result;
  }

  /** A blob's bytes. Blob ids are content hashes, so the browser cache may keep them forever. */
  /** With `grant` (a visitor's way in), the download carries no credential. */
  async blob(id, grant = null) {
    const url = `/apps/${this.app}/blobs/${id}`;
    let cache = null;
    try { cache = await caches.open("mero-blobs"); } catch { /* no Cache API */ }
    const hit = cache && (await cache.match(url));
    let resp = hit;
    if (!resp && grant) {
      resp = await fetch(`${url}?grant=${encodeURIComponent(grant)}`);
      if (!resp.ok) throw new ApiError(resp.status, await resp.json().catch(() => null));
    }
    resp ||= await request(url, {}, this.app);
    const bytes = new Uint8Array(await resp.clone().arrayBuffer());
    const sum = Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)), (b) => b.toString(16).padStart(2, "0")).join("");
    if (sum !== id) throw new Error(`blob ${id} does not match its id`);
    if (cache && !hit) try { await cache.put(url, resp); } catch { /* quota */ }
    return bytes;
  }

  /** Every pack of the manifest, in an ObjectStore; `onProgress(done, total, bytes)`. */
  loadObjects(onProgress = () => {}) {
    if (!this.loading) {
      this.loading = (async () => {
        // The object format follows from the ids: 40 hex digits for SHA-1, 64 for SHA-256.
        const refs = await this.view("refs");
        const store = new ObjectStore(refs.refs[0]?.oid.length === 64 ? "sha256" : "sha1");
        let from = 0, epoch = 0, done = 0, bytes = 0, total = 0;
        for (;;) {
          const page = await this.view(session.visitor ? "packLinks" : "packsSince", { epoch, from });
          epoch = page.epoch; total = page.total;
          for (const p of page.packs) {
            const [pack, idx] = await Promise.all([this.blob(p.pack, p.packGrant), this.blob(p.idx, p.idxGrant)]);
            store.addPack(pack, idx);
            bytes += pack.length; done += 1;
            onProgress(done, total, bytes);
          }
          from = page.from + page.packs.length;
          if (!page.packs.length || from >= total) break;
        }
        onProgress(total, total, bytes);
        this.objects = store;
        return store;
      })();
      this.loading.catch(() => { this.loading = null; });
    }
    return this.loading;
  }

  invalidate() { this.loading = null; this.objects = null; }

  /** A public link (devserver route; a node asks for the manager's passkey). */
  async createPublicLink() {
    return (await request(`/apps/${this.app}/public-links`, { method: "POST", headers: { "Content-Type": "application/json" }, body: "{}" }, this.app)).json();
  }

  /** Live app events (EventSource cannot send headers, so the devserver takes ?as=). */
  events(onEvent) {
    if (session.visitor) return () => {};
    const es = new EventSource(`/apps/${this.app}/events?as=${encodeURIComponent(session.account)}`);
    for (const kind of ["Pushed", "Compacted", "SettingsChanged", "PullChanged", "IssueChanged", "Verified"]) {
      es.addEventListener(kind, (e) => onEvent(kind, JSON.parse(e.data)));
    }
    return () => es.close();
  }
}
