// Tree and line diffs, computed in the browser from the objects in the packs.

import { isBinary, text } from "./git.js";

/** Files that differ between two trees (either may be null): [{ path, status, oldOid, newOid }] */
export async function diffTrees(store, oldTree, newTree, prefix = "", out = []) {
  const a = oldTree ? await store.tree(oldTree) : [];
  const b = newTree ? await store.tree(newTree) : [];
  const names = new Set([...a.map((e) => e.name), ...b.map((e) => e.name)]);
  for (const name of [...names].sort()) {
    const x = a.find((e) => e.name === name), y = b.find((e) => e.name === name);
    if (x && y && x.oid === y.oid) continue;
    const xDir = x?.mode.startsWith("4"), yDir = y?.mode.startsWith("4");
    const path = prefix + name;
    if (xDir || yDir) {
      await diffTrees(store, xDir ? x.oid : null, yDir ? y.oid : null, path + "/", out);
      if (x && !xDir) out.push({ path, status: "deleted", oldOid: x.oid, newOid: null });
      if (y && !yDir) out.push({ path, status: "added", oldOid: null, newOid: y.oid });
    } else {
      out.push({ path, status: !x ? "added" : !y ? "deleted" : "modified", oldOid: x?.oid ?? null, newOid: y?.oid ?? null });
    }
  }
  return out;
}

/** Myers' O(ND) diff over lines: [{ op: " " | "-" | "+", text, a, b }] */
export function diffLines(aLines, bLines) {
  const n = aLines.length, m = bLines.length, max = n + m;
  const v = new Int32Array(2 * max + 2);
  const trace = [];
  outer: for (let d = 0; d <= max; d++) {
    trace.push(v.slice());
    for (let k = -d; k <= d; k += 2) {
      let x = k === -d || (k !== d && v[max + k - 1] < v[max + k + 1]) ? v[max + k + 1] : v[max + k - 1] + 1;
      let y = x - k;
      while (x < n && y < m && aLines[x] === bLines[y]) { x++; y++; }
      v[max + k] = x;
      if (x >= n && y >= m) break outer;
    }
  }
  const ops = [];
  let x = n, y = m;
  for (let d = trace.length - 1; d >= 0; d--) {
    const vv = trace[d], k = x - y;
    const prevK = k === -d || (k !== d && vv[max + k - 1] < vv[max + k + 1]) ? k + 1 : k - 1;
    const px = vv[max + prevK], py = px - prevK;
    while (x > px && y > py) { x--; y--; ops.push({ op: " ", text: aLines[x], a: x + 1, b: y + 1 }); }
    if (d > 0) {
      if (x === px) { y--; ops.push({ op: "+", text: bLines[y], a: null, b: y + 1 }); }
      else { x--; ops.push({ op: "-", text: aLines[x], a: x + 1, b: null }); }
    }
  }
  return ops.reverse();
}

/** Groups an edit script into hunks with `context` lines around each change. */
export function hunks(ops, context = 3) {
  const out = [];
  let cur = null, lastChange = -Infinity;
  ops.forEach((o, i) => {
    if (o.op !== " ") {
      if (!cur || i - lastChange > context * 2) {
        cur = { lines: ops.slice(Math.max(0, i - context), i) };
        out.push(cur);
      } else {
        cur.lines.push(...ops.slice(cur.end, i));
      }
      cur.lines.push(o);
      cur.end = i + 1;
      lastChange = i;
    }
  });
  for (const h of out) {
    h.lines.push(...ops.slice(h.end, Math.min(ops.length, h.end + context)));
    const firstA = h.lines.find((l) => l.a)?.a ?? 0, firstB = h.lines.find((l) => l.b)?.b ?? 0;
    h.header = `@@ -${firstA},${h.lines.filter((l) => l.op !== "+").length} +${firstB},${h.lines.filter((l) => l.op !== "-").length} @@`;
  }
  return out;
}

const splitLines = (s) => (s === "" ? [] : s.replace(/\n$/, "").split("\n"));

/** A file change with its hunks, or `binary` / `tooLarge`. */
export async function fileDiff(store, change) {
  const [a, b] = await Promise.all([
    change.oldOid ? store.get(change.oldOid) : null,
    change.newOid ? store.get(change.newOid) : null,
  ]);
  if ((a && isBinary(a.data)) || (b && isBinary(b.data))) return { ...change, binary: true, adds: 0, dels: 0 };
  const al = splitLines(a ? text(a.data) : ""), bl = splitLines(b ? text(b.data) : "");
  if (al.length + bl.length > 20000) return { ...change, tooLarge: true, adds: 0, dels: 0 };
  const ops = diffLines(al, bl);
  return {
    ...change,
    hunks: hunks(ops),
    adds: ops.filter((o) => o.op === "+").length,
    dels: ops.filter((o) => o.op === "-").length,
  };
}
