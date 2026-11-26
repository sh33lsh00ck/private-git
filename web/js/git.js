// Reading git objects in the browser, straight from the packs the app lists.
//
// The app never sees file contents, so the browser does what `git` does on a clone: it
// downloads each pack and its .idx (blobs of the app), finds objects through the index,
// inflates them with the browser's DecompressionStream, applies deltas, and checks every
// object's SHA-1 against its id before using it.

const TYPES = { 1: "commit", 2: "tree", 3: "blob", 4: "tag", 6: "ofs-delta", 7: "ref-delta" };
const td = new TextDecoder();

export const hexOf = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");

/** idx v2 -> [{ oid, offset }]; `hl` is the id length: 20 (SHA-1) or 32 (SHA-256). */
function parseIdx(buf, hl) {
  const v = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  if (v.getUint32(0) !== 0xff744f63 || v.getUint32(4) !== 2) throw new Error("unsupported .idx (need version 2)");
  const n = v.getUint32(8 + 255 * 4);
  const names = 8 + 256 * 4;
  const offsets = names + n * hl + n * 4;
  const large = offsets + n * 4;
  const out = new Array(n);
  for (let i = 0; i < n; i++) {
    const oid = hexOf(buf.subarray(names + i * hl, names + i * hl + hl));
    let off = v.getUint32(offsets + i * 4);
    if (off & 0x80000000) {
      const j = off & 0x7fffffff;
      off = Number(v.getBigUint64(large + j * 8));
    }
    out[i] = { oid, offset: off };
  }
  return out;
}

async function inflate(bytes) {
  const stream = new Blob([bytes]).stream().pipeThrough(new DecompressionStream("deflate"));
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

function applyDelta(base, delta) {
  let p = 0;
  const varint = () => {
    let r = 0, s = 0, c;
    do { c = delta[p++]; r |= (c & 0x7f) << s; s += 7; } while (c & 0x80);
    return r;
  };
  const srcSize = varint();
  if (srcSize !== base.length) throw new Error("delta base size mismatch");
  const out = new Uint8Array(varint());
  let o = 0;
  while (p < delta.length) {
    const op = delta[p++];
    if (op & 0x80) {
      let off = 0, size = 0;
      if (op & 0x01) off |= delta[p++];
      if (op & 0x02) off |= delta[p++] << 8;
      if (op & 0x04) off |= delta[p++] << 16;
      if (op & 0x08) off |= delta[p++] * 0x1000000;
      if (op & 0x10) size |= delta[p++];
      if (op & 0x20) size |= delta[p++] << 8;
      if (op & 0x40) size |= delta[p++] << 16;
      if (size === 0) size = 0x10000;
      out.set(base.subarray(off, off + size), o);
      o += size;
    } else if (op) {
      out.set(delta.subarray(p, p + op), o);
      p += op; o += op;
    } else throw new Error("bad delta opcode");
  }
  return out;
}

class Pack {
  constructor(bytes, idxBytes, hl) {
    this.bytes = bytes;
    this.hl = hl;
    const entries = parseIdx(idxBytes, hl).sort((a, b) => a.offset - b.offset);
    this.byOffset = new Map();
    for (let i = 0; i < entries.length; i++) {
      const end = i + 1 < entries.length ? entries[i + 1].offset : bytes.length - hl;
      this.byOffset.set(entries[i].offset, { oid: entries[i].oid, end });
    }
    this.entries = entries;
  }

  /** The object at `offset`, deltas resolved: { type, data } */
  async read(offset, store) {
    const b = this.bytes;
    let p = offset;
    let c = b[p++];
    const type = (c >> 4) & 7;
    while (c & 0x80) c = b[p++];
    let baseOffset = null, baseOid = null;
    if (type === 6) {
      c = b[p++];
      let ofs = c & 0x7f;
      while (c & 0x80) { c = b[p++]; ofs = ((ofs + 1) * 128) + (c & 0x7f); }
      baseOffset = offset - ofs;
    } else if (type === 7) {
      baseOid = hexOf(b.subarray(p, p + this.hl));
      p += this.hl;
    }
    const { end } = this.byOffset.get(offset);
    const data = await inflate(b.subarray(p, end));
    if (type === 6) {
      const base = await this.read(baseOffset, store);
      return { type: base.type, data: applyDelta(base.data, data) };
    }
    if (type === 7) {
      const base = await store.get(baseOid);
      return { type: base.type, data: applyDelta(base.data, data) };
    }
    return { type: TYPES[type], data };
  }
}

async function objectId(type, data, algo) {
  const header = new TextEncoder().encode(`${type} ${data.length}\0`);
  const all = new Uint8Array(header.length + data.length);
  all.set(header); all.set(data, header.length);
  return hexOf(new Uint8Array(await crypto.subtle.digest(algo, all)));
}

export class ObjectStore {
  /** `format`: "sha1" or "sha256", the repository's object format. */
  constructor(format = "sha1") {
    this.hl = format === "sha256" ? 32 : 20;
    this.algo = format === "sha256" ? "SHA-256" : "SHA-1";
    this.where = new Map(); // oid -> [pack, offset]
    this.cache = new Map(); // oid -> Promise<{type, data}>
    this.packs = [];
  }

  addPack(packBytes, idxBytes) {
    const pack = new Pack(packBytes, idxBytes, this.hl);
    this.packs.push(pack);
    for (const e of pack.entries) if (!this.where.has(e.oid)) this.where.set(e.oid, [pack, e.offset]);
  }

  has(oid) { return this.where.has(oid); }
  get size() { return this.where.size; }

  get(oid) {
    if (!this.cache.has(oid)) {
      const at = this.where.get(oid);
      if (!at) return Promise.reject(new Error(`object ${oid.slice(0, 10)} is not in any pack`));
      const p = at[0].read(at[1], this).then(async (obj) => {
        if (await objectId(obj.type, obj.data, this.algo) !== oid) throw new Error(`object ${oid} does not match its id`);
        return obj;
      });
      this.cache.set(oid, p);
      if (this.cache.size > 20000) this.cache.delete(this.cache.keys().next().value);
    }
    return this.cache.get(oid);
  }

  async commit(oid) {
    const o = await this.get(oid);
    if (o.type === "tag") return this.commit(parseTag(o.data).object);
    if (o.type !== "commit") throw new Error(`${oid} is a ${o.type}, not a commit`);
    return { oid, ...parseCommit(o.data) };
  }

  async tree(oid) {
    const o = await this.get(oid);
    if (o.type !== "tree") throw new Error(`${oid} is a ${o.type}, not a tree`);
    return parseTree(o.data, this.hl);
  }

  /** The entry at `path` (array of names) under tree `treeOid`, or null. Root: {mode:"40000"} */
  async entryAt(treeOid, path) {
    let cur = { mode: "40000", oid: treeOid, name: "" };
    for (const name of path) {
      if (!cur.mode.startsWith("4")) return null;
      const next = (await this.tree(cur.oid)).find((e) => e.name === name);
      if (!next) return null;
      cur = next;
    }
    return cur;
  }

  /** Every file under a tree: [{ path, oid, mode }] */
  async walk(treeOid, prefix = "", out = [], limit = 5000) {
    for (const e of await this.tree(treeOid)) {
      if (out.length >= limit) break;
      const path = prefix + e.name;
      if (e.mode.startsWith("4")) await this.walk(e.oid, path + "/", out, limit);
      else out.push({ path, oid: e.oid, mode: e.mode });
    }
    return out;
  }
}

function parsePerson(s) {
  const m = /^(.*) <(.*)> (\d+) ([+-]\d{4})$/.exec(s);
  return m ? { name: m[1], email: m[2], time: Number(m[3]), tz: m[4] } : { name: s, email: "", time: 0, tz: "+0000" };
}

export function parseCommit(data) {
  const text = td.decode(data);
  const split = text.indexOf("\n\n");
  const head = split >= 0 ? text.slice(0, split) : text;
  const message = split >= 0 ? text.slice(split + 2) : "";
  const c = { parents: [], message };
  for (const line of head.split("\n")) {
    const sp = line.indexOf(" ");
    const k = line.slice(0, sp), v = line.slice(sp + 1);
    if (k === "tree") c.tree = v;
    else if (k === "parent") c.parents.push(v);
    else if (k === "author") c.author = parsePerson(v);
    else if (k === "committer") c.committer = parsePerson(v);
  }
  c.subject = message.split("\n")[0];
  return c;
}

export function parseTag(data) {
  const text = td.decode(data);
  const t = {};
  for (const line of text.split("\n\n")[0].split("\n")) {
    const sp = line.indexOf(" ");
    t[line.slice(0, sp)] = line.slice(sp + 1);
  }
  t.message = text.split("\n\n").slice(1).join("\n\n");
  return t;
}

export function parseTree(data, hl = 20) {
  const out = [];
  let p = 0;
  while (p < data.length) {
    const sp = data.indexOf(0x20, p);
    const nul = data.indexOf(0, sp);
    out.push({
      mode: td.decode(data.subarray(p, sp)),
      name: td.decode(data.subarray(sp + 1, nul)),
      oid: hexOf(data.subarray(nul + 1, nul + 1 + hl)),
    });
    p = nul + 1 + hl;
  }
  // Folders first, then names, as code hosts list them.
  return out.sort((a, b) => (b.mode.startsWith("4") - a.mode.startsWith("4")) || a.name.localeCompare(b.name));
}

export const isBinary = (data) => data.subarray(0, 8000).includes(0);
export const text = (data) => td.decode(data);
