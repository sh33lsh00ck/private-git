// Small renderers: escaping, Markdown, syntax colouring, relative times, icons, commit graph.

export const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));

export function ago(seconds) {
  const s = Math.max(0, Date.now() / 1000 - Number(seconds));
  const units = [["year", 31536000], ["month", 2592000], ["week", 604800], ["day", 86400], ["hour", 3600], ["minute", 60]];
  for (const [u, n] of units) if (s >= n) { const k = Math.floor(s / n); return `${k} ${u}${k > 1 ? "s" : ""} ago`; }
  return "just now";
}

export const date = (seconds) => new Date(Number(seconds) * 1000).toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" });

export function bytes(n) {
  n = Number(n);
  if (n < 1024) return `${n} B`;
  if (n < 1048576) return `${(n / 1024).toFixed(1)} KiB`;
  return `${(n / 1048576).toFixed(1)} MiB`;
}

export const short = (oid) => String(oid || "").slice(0, 7);

const ICONS = {
  folder: '<path d="M1.75 2.5h4.4l1.5 1.5h6.6c.41 0 .75.34.75.75v8.5c0 .41-.34.75-.75.75H1.75A.75.75 0 0 1 1 13.25V3.25c0-.41.34-.75.75-.75Z"/>',
  file: '<path d="M3.75 1.5h5.5L13 5.25v9a.75.75 0 0 1-.75.75h-8.5A.75.75 0 0 1 3 14.25v-12c0-.41.34-.75.75-.75Zm5 .75V5.5h3.25" fill="none" stroke="currentColor" stroke-width="1.2"/>',
  branch: '<circle cx="4.5" cy="3.5" r="1.75" fill="none" stroke="currentColor" stroke-width="1.3"/><circle cx="4.5" cy="12.5" r="1.75" fill="none" stroke="currentColor" stroke-width="1.3"/><circle cx="11.5" cy="5.5" r="1.75" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M4.5 5.25v5.5M11.5 7.25c0 2.5-3 2.5-6.2 4" fill="none" stroke="currentColor" stroke-width="1.3"/>',
  tag: '<path d="M1.75 2.5h5.1l7 7-5.1 5.1-7-7V2.5Z" fill="none" stroke="currentColor" stroke-width="1.3"/><circle cx="4.75" cy="5.5" r="1.1"/>',
  commit: '<circle cx="8" cy="8" r="2.6" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M1 8h4.4M10.6 8H15" stroke="currentColor" stroke-width="1.4"/>',
  shield: '<path d="M8 1.2 2.5 3.3v4.2c0 3.3 2.3 6 5.5 7.3 3.2-1.3 5.5-4 5.5-7.3V3.3L8 1.2Z" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="m5.6 8 1.7 1.7L10.6 6.4" fill="none" stroke="currentColor" stroke-width="1.4"/>',
  lock: '<rect x="3" y="7" width="10" height="7.5" rx="1.3" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M5.2 7V5a2.8 2.8 0 0 1 5.6 0v2" fill="none" stroke="currentColor" stroke-width="1.3"/>',
  copy: '<rect x="5" y="5" width="9" height="9.5" rx="1.3" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M3.5 11H2.8A.8.8 0 0 1 2 10.2V2.8c0-.44.36-.8.8-.8h7.4c.44 0 .8.36.8.8v.7" fill="none" stroke="currentColor" stroke-width="1.3"/>',
  pulse: '<path d="M1 8h3l2-5 4 10 2-5h3" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/>',
  gear: '<circle cx="8" cy="8" r="2.3" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M8 1.5v2M8 12.5v2M1.5 8h2M12.5 8h2M3.4 3.4l1.4 1.4M11.2 11.2l1.4 1.4M3.4 12.6l1.4-1.4M11.2 4.8l1.4-1.4" stroke="currentColor" stroke-width="1.3"/>',
  chart: '<path d="M2 14V8M6 14V3M10 14V6M14 14v-4" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"/>',
  code: '<path d="m5.5 4-4 4 4 4M10.5 4l4 4-4 4" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/>',
  pr: '<circle cx="4" cy="3.5" r="1.7" fill="none" stroke="currentColor" stroke-width="1.3"/><circle cx="4" cy="12.5" r="1.7" fill="none" stroke="currentColor" stroke-width="1.3"/><circle cx="12" cy="12.5" r="1.7" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M4 5.2v5.6M12 10.8V6.5a2 2 0 0 0-2-2H7.5m0 0L9.3 2.7M7.5 4.5l1.8 1.8" fill="none" stroke="currentColor" stroke-width="1.3"/>',
  issue: '<circle cx="8" cy="8" r="6" fill="none" stroke="currentColor" stroke-width="1.3"/><circle cx="8" cy="8" r="1.3"/>',
  globe: '<circle cx="8" cy="8" r="6.2" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M1.8 8h12.4M8 1.8c1.8 1.7 2.6 3.8 2.6 6.2S9.8 12.5 8 14.2C6.2 12.5 5.4 10.4 5.4 8S6.2 3.5 8 1.8Z" fill="none" stroke="currentColor" stroke-width="1.2"/>',
  check: '<path d="m3 8.5 3.2 3L13 4.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>',
};

export const icon = (name, cls = "") => `<svg class="ic ${cls}" viewBox="0 0 16 16" aria-hidden="true" fill="currentColor">${ICONS[name] || ""}</svg>`;

// ---- Markdown (a safe subset: everything is escaped first) ----

function inline(s) {
  return esc(s)
    .replace(/`([^`]+)`/g, "<code>$1</code>")
    .replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>")
    .replace(/(^|[^*])\*([^*]+)\*/g, "$1<em>$2</em>")
    .replace(/\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g, '<a href="$2" rel="noopener noreferrer" target="_blank">$1</a>');
}

export function markdown(src) {
  const lines = src.replace(/\r/g, "").split("\n");
  const out = [];
  let i = 0;
  while (i < lines.length) {
    const l = lines[i];
    if (/^```/.test(l)) {
      const body = [];
      i++;
      while (i < lines.length && !/^```/.test(lines[i])) body.push(lines[i++]);
      i++;
      out.push(`<pre><code>${esc(body.join("\n"))}</code></pre>`);
    } else if (/^#{1,6} /.test(l)) {
      const n = l.match(/^#+/)[0].length;
      out.push(`<h${n}>${inline(l.slice(n + 1))}</h${n}>`);
      i++;
    } else if (/^\s*[-*] /.test(l)) {
      const items = [];
      while (i < lines.length && /^\s*[-*] /.test(lines[i])) items.push(`<li>${inline(lines[i++].replace(/^\s*[-*] /, ""))}</li>`);
      out.push(`<ul>${items.join("")}</ul>`);
    } else if (/^\s*\d+\. /.test(l)) {
      const items = [];
      while (i < lines.length && /^\s*\d+\. /.test(lines[i])) items.push(`<li>${inline(lines[i++].replace(/^\s*\d+\. /, ""))}</li>`);
      out.push(`<ol>${items.join("")}</ol>`);
    } else if (/^> /.test(l)) {
      const q = [];
      while (i < lines.length && /^> /.test(lines[i])) q.push(inline(lines[i++].slice(2)));
      out.push(`<blockquote>${q.join("<br>")}</blockquote>`);
    } else if (l.trim() === "") {
      i++;
    } else {
      const para = [];
      while (i < lines.length && lines[i].trim() !== "" && !/^(#{1,6} |```|\s*[-*] |> )/.test(lines[i])) para.push(inline(lines[i++]));
      out.push(`<p>${para.join(" ")}</p>`);
    }
  }
  return out.join("\n");
}

// ---- syntax colouring (a light, language-agnostic pass) ----

const KEYWORDS = new Set(("as async await break case catch class const continue def default defer do elif else enum export extends false " +
  "final finally fn for from func function go if impl import in interface let loop match mod module mut new nil none null " +
  "package pub return self static struct super switch this throw trait true try type typeof use var void while with yield").split(" "));
const TOKENS = /(\/\/.*$|#(?!include).*$|\/\*.*?\*\/)|("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|`[^`]*`)|\b(\d[\d_.xXa-fA-F]*)\b|\b([A-Za-z_][\w]*)\b/g;

export function highlight(line, ext) {
  if (["md", "txt", ""].includes(ext)) return esc(line);
  let out = "", last = 0, m;
  TOKENS.lastIndex = 0;
  while ((m = TOKENS.exec(line))) {
    out += esc(line.slice(last, m.index));
    if (m[1] && (ext !== "md")) out += `<span class="t-c">${esc(m[1])}</span>`;
    else if (m[2]) out += `<span class="t-s">${esc(m[2])}</span>`;
    else if (m[3]) out += `<span class="t-n">${esc(m[3])}</span>`;
    else if (m[4] && KEYWORDS.has(m[4])) out += `<span class="t-k">${esc(m[4])}</span>`;
    else out += esc(m[0]);
    last = TOKENS.lastIndex;
  }
  return out + esc(line.slice(last));
}

// ---- languages ----

const LANGS = {
  ts: ["TypeScript", "#3178c6"], tsx: ["TypeScript", "#3178c6"], js: ["JavaScript", "#e5b700"], jsx: ["JavaScript", "#e5b700"],
  mjs: ["JavaScript", "#e5b700"], rs: ["Rust", "#c4582f"], py: ["Python", "#3572a5"], go: ["Go", "#00add8"],
  css: ["CSS", "#663399"], scss: ["CSS", "#663399"], html: ["HTML", "#e34c26"], md: ["Markdown", "#4a6f8a"],
  json: ["JSON", "#7a8794"], toml: ["TOML", "#9c4221"], yml: ["YAML", "#cb171e"], yaml: ["YAML", "#cb171e"],
  sh: ["Shell", "#4e9a06"], java: ["Java", "#b07219"], kt: ["Kotlin", "#a97bff"], swift: ["Swift", "#f05138"],
  c: ["C", "#555555"], h: ["C", "#555555"], cpp: ["C++", "#f34b7d"], sql: ["SQL", "#e38c00"],
};
export const extOf = (path) => { const m = /\.([^./]+)$/.exec(path); return m ? m[1].toLowerCase() : ""; };
export const langOf = (path) => LANGS[extOf(path)] || ["Other", "#9aa4ae"];

// ---- commit graph (lanes, one row per commit, newest first) ----

const LANE = 14, ROW = 44, COLORS = ["#2f6fdb", "#d9480f", "#2b8a3e", "#ae3ec9", "#e8590c", "#0c8599", "#c2255c"];

export function graphRows(commits) {
  let lanes = [];
  const rows = [];
  for (const c of commits) {
    let col = lanes.indexOf(c.oid);
    const before = lanes.slice();
    if (col < 0) { col = before.length; before.push(c.oid); }
    const after = before.map((o) => (o === c.oid ? null : o));
    const [first, ...rest] = c.parents;
    if (first) after[col] = after.includes(first) && after.indexOf(first) !== col ? null : first;
    for (const p of rest) if (!after.includes(p)) { const free = after.indexOf(null); if (free >= 0 && free !== col) after[free] = p; else after.push(p); }
    while (after.length && after[after.length - 1] === null) after.pop();
    rows.push({ col, before, after, parents: c.parents });
    lanes = after;
  }
  const width = Math.max(1, ...rows.map((r) => Math.max(r.before.length, r.after.length)));
  return rows.map((r) => graphSvg(r, width));
}

function graphSvg({ col, before, after, parents }, width) {
  const x = (i) => 8 + i * LANE, mid = ROW / 2, color = (i) => COLORS[i % COLORS.length];
  const parts = [];
  before.forEach((o, i) => {
    if (o === null) return;
    if (i === col || o === before[col]) parts.push(`<path d="M${x(i)} 0 C ${x(i)} ${mid / 2}, ${x(col)} ${mid / 2}, ${x(col)} ${mid}" stroke="${color(i)}"/>`);
    else {
      const j = after.indexOf(o);
      if (j >= 0) parts.push(`<path d="M${x(i)} 0 C ${x(i)} ${mid}, ${x(j)} ${mid}, ${x(j)} ${ROW}" stroke="${color(j)}"/>`);
    }
  });
  for (const p of parents) {
    const j = after.indexOf(p);
    if (j >= 0) parts.push(`<path d="M${x(col)} ${mid} C ${x(col)} ${ROW - mid / 2}, ${x(j)} ${ROW - mid / 2}, ${x(j)} ${ROW}" stroke="${color(j)}"/>`);
  }
  parts.push(`<circle cx="${x(col)}" cy="${mid}" r="4.2" fill="var(--bg)" stroke="${color(col)}" stroke-width="2.2"/>`);
  return `<svg class="graph" width="${8 + width * LANE}" height="${ROW}" viewBox="0 0 ${8 + width * LANE} ${ROW}" fill="none" stroke-width="2">${parts.join("")}</svg>`;
}
