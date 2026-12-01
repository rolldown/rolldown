// node diffout.mjs DIR_A DIR_B
// Compares two build outputs. Files are matched by name with the content hash stripped
// (hashes change whenever bytes change). JS files are compared raw, then after reprinting both
// with oxc (no compress, no mangle, whitespace removed, comments dropped).
import fs from 'node:fs';
import path from 'node:path';
import { minifySync } from '/home/user/rd-main/packages/rolldown/dist/utils-index.mjs';

const [A, B] = process.argv.slice(2);
const walk = (d, p = '') =>
  fs
    .readdirSync(path.join(d, p), { withFileTypes: true })
    .flatMap((e) => (e.isDirectory() ? walk(d, path.join(p, e.name)) : [path.join(p, e.name)]));
// strip hash like name.DaUZLXtX.js / name-Dx00BJr5.js
const key = (f) =>
  f.replace(/[.-][A-Za-z0-9_-]{8}(?=\.(js|css|map|js\.map|css\.map|mjs|wasm|svg|png|woff2?)$)/, '');
const index = (d) => {
  const m = new Map();
  for (const f of walk(d)) {
    const k = key(f);
    if (m.has(k)) m.set(k, [].concat(m.get(k), f));
    else m.set(k, f);
  }
  return m;
};
const ia = index(A),
  ib = index(B);
const norm = (code, f) => {
  // Hashed chunk names inside code differ between variants; neutralize them.
  code = code.replace(
    /(?<=["'`/])([A-Za-z0-9_$.-]+?)[.-][A-Za-z0-9_-]{8}\.(js|css)/g,
    '$1.HASH.$2',
  );
  code = code.replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, 'UUID');
  const r = minifySync(f, code, {
    compress: false,
    mangle: false,
    codegen: { removeWhitespace: true },
    comments: false,
    sourcemap: false,
  });
  if (r.errors?.length) return 'PARSE-ERROR ' + JSON.stringify(r.errors[0]).slice(0, 200);
  return r.code;
};
const s = {
  onlyA: [],
  onlyB: [],
  identical: 0,
  wsOnly: 0,
  differ: [],
  bytesA: 0,
  bytesB: 0,
  nonJsDiffer: [],
};
const arr = (x) => [].concat(x);
for (const [k, fa0] of ia) {
  const fb0 = ib.get(k);
  if (!fb0) {
    s.onlyA.push(k);
    continue;
  }
  if (k.endsWith('.map')) continue;
  const fa = arr(fa0),
    fb = arr(fb0);
  const ra = fa.map((f) => fs.readFileSync(path.join(A, f), 'utf8')),
    rb = fb.map((f) => fs.readFileSync(path.join(B, f), 'utf8'));
  const isJs = /\.(js|mjs)$/.test(k);
  if (isJs) {
    for (const c of ra) s.bytesA += Buffer.byteLength(c);
    for (const c of rb) s.bytesB += Buffer.byteLength(c);
  }
  const hn = (c) =>
    c.replace(/(?<=["'`/])([A-Za-z0-9_$.-]+?)[.-][A-Za-z0-9_-]{8}\.(js|css)/g, '$1.HASH.$2');
  // exact (hash-neutralized) matches first
  const left = rb.map(hn);
  const restA = [];
  for (const c of ra) {
    const i = left.indexOf(hn(c));
    if (i >= 0) {
      left.splice(i, 1);
      s.identical++;
    } else restA.push(c);
  }
  if (!restA.length && !left.length) continue;
  if (!isJs) {
    s.nonJsDiffer.push(k);
    continue;
  }
  const nb = left.map((c) => norm(c, k));
  for (const c of restA) {
    const n = norm(c, k);
    const i = nb.indexOf(n);
    if (i >= 0) {
      nb.splice(i, 1);
      s.wsOnly++;
    } else s.differ.push(k);
  }
  for (const _ of nb) s.differ.push(k + ' (B)');
}
for (const k of ib.keys()) if (!ia.has(k)) s.onlyB.push(k);
console.log(
  JSON.stringify(
    {
      ...s,
      differCount: s.differ.length,
      differ: s.differ.slice(0, 30),
      onlyBCount: s.onlyB.length,
      onlyB: s.onlyB.slice(0, 8),
    },
    null,
    0,
  ),
);
