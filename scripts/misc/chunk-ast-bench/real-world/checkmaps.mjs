// node checkmaps.mjs DIR : validate every *.js.map in DIR (recursive).
// Per map: decode VLQ mappings; count segments whose generated line/col is outside the JS file,
// whose source/original line/col is outside sourcesContent, and, for segments carrying a name,
// whether the original text at that position starts with the name (or `name` appears within the
// next few chars, to allow for `this.`/`#`/quotes). Prints totals.
import fs from 'node:fs';
import path from 'node:path';

const B64 = Object.fromEntries(
  'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/'
    .split('')
    .map((c, i) => [c, i]),
);
function* decode(mappings) {
  let gl = 0,
    src = 0,
    ol = 0,
    oc = 0,
    nm = 0;
  for (const line of mappings.split(';')) {
    let gc = 0;
    if (line)
      for (const seg of line.split(',')) {
        const v = [];
        let shift = 0,
          val = 0;
        for (const ch of seg) {
          const d = B64[ch];
          val += (d & 31) << shift;
          if (d & 32) shift += 5;
          else {
            v.push(val & 1 ? -(val >>> 1) : val >>> 1);
            val = 0;
            shift = 0;
          }
        }
        gc += v[0];
        if (v.length >= 4) {
          src += v[1];
          ol += v[2];
          oc += v[3];
        }
        if (v.length === 5) nm += v[4];
        yield { gl, gc, len: v.length, src, ol, oc, nm };
      }
    gl++;
  }
}
const walk = (d) =>
  fs
    .readdirSync(d, { withFileTypes: true })
    .flatMap((e) => (e.isDirectory() ? walk(path.join(d, e.name)) : [path.join(d, e.name)]));
const t = {
  maps: 0,
  segs: 0,
  srcSegs: 0,
  genOOB: 0,
  origOOB: 0,
  named: 0,
  nameOk: 0,
  noContent: 0,
  emptySources: 0,
  badMaps: [],
};
for (const f of walk(process.argv[2]).filter((f) => f.endsWith('.js.map'))) {
  const m = JSON.parse(fs.readFileSync(f, 'utf8'));
  t.maps++;
  if (!m.sources.length) t.emptySources++;
  const gen = fs.readFileSync(f.slice(0, -4), 'utf8').split('\n');
  const srcLines = (m.sourcesContent ?? []).map((c) => (c == null ? null : c.split('\n')));
  let bad = 0;
  for (const s of decode(m.mappings)) {
    t.segs++;
    if (s.gl >= gen.length || s.gc > gen[s.gl].length) {
      t.genOOB++;
      bad++;
    }
    if (s.len < 4) continue;
    t.srcSegs++;
    const sl = srcLines[s.src];
    if (!sl) {
      t.noContent++;
      continue;
    }
    if (s.ol >= sl.length || s.oc > sl[s.ol].length) {
      t.origOOB++;
      bad++;
      continue;
    }
    if (s.len === 5) {
      t.named++;
      const name = m.names[s.nm];
      const at = sl[s.ol].slice(s.oc, s.oc + name.length + 8);
      if (at.startsWith(name) || at.includes(name)) t.nameOk++;
    }
  }
  if (bad) t.badMaps.push([path.basename(f), bad]);
}
console.log(
  JSON.stringify({
    ...t,
    nameOkPct: +((100 * t.nameOk) / t.named).toFixed(3),
    badMaps: t.badMaps.slice(0, 10),
    badMapCount: t.badMaps.length,
  }),
);
