import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';

function runFresh(file, checkExpr) {
  const url = JSON.stringify(new URL(file, import.meta.url).href);
  const script = `const mod = await import(${url}); console.log(JSON.stringify(${checkExpr}));`;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', script], { encoding: 'utf8' }),
  );
}

// Compare each bundled entry in a fresh process against running the source directly in Node.
assert.deepEqual(
  runFresh(
    './dist/dep-entry.js',
    '{ val: mod.readDep(true), len: mod.readDepLen(true), styleLoaded: !!globalThis.styleLoaded, depReady: !!globalThis.depState?.ready }',
  ),
  { val: 'dep-long-string-value', len: 21, styleLoaded: true, depReady: true },
  'dep-entry',
);

assert.deepEqual(
  runFresh(
    './dist/barrel-entry.js',
    '{ val: mod.readBarrel(true), barrelEffectLoaded: !!globalThis.barrelEffectLoaded }',
  ),
  { val: 'barrel-long-string-value', barrelEffectLoaded: true },
  'barrel-entry',
);

assert.deepEqual(
  runFresh(
    './dist/ns-barrel-entry.js',
    '{ val: mod.readNsBarrel(true), barrelEffectLoaded: !!globalThis.barrelEffectLoaded }',
  ),
  { val: 'barrel-long-string-value', barrelEffectLoaded: true },
  'ns-barrel-entry',
);

if (!globalThis.__configName || globalThis.__configName === 'cjs') {
  assert.deepEqual(
    runFresh(
      './dist/pure-mid-entry.js',
      '{ val: mod.readPureMid(true), midEffectLoaded: !!globalThis.midEffectLoaded }',
    ),
    { val: 'leaf-long-string-value', midEffectLoaded: true },
    'pure-mid-entry',
  );
}

assert.deepEqual(
  runFresh(
    './dist/wrapped-entry.js',
    '{ val: mod.readWrapped(true), wrappedStyleLoaded: !!globalThis.wrappedStyleLoaded }',
  ),
  { val: 'wrapped-long-string-value', wrappedStyleLoaded: true },
  'wrapped-entry',
);

assert.deepEqual(
  runFresh('./dist/live-entry.js', '{ val: mod.live() }'),
  {
    val: [
      'dep-long-string-value',
      'barrel-long-string-value',
      'leaf-long-string-value',
      'wrapped-long-string-value',
      'wrapped-long-string-value',
    ],
  },
  'live-entry',
);

// Verify no unused constant bindings are imported by the inlined-only entries.
for (const [file, binding] of [
  ['./dist/dep-entry.js', /\bDEP_VALUE\b/],
  ['./dist/barrel-entry.js', /\bBARREL_VALUE\b/],
  ['./dist/ns-barrel-entry.js', /\bBARREL_VALUE\b/],
  ['./dist/wrapped-entry.js', /\bWRAPPED_VALUE\b/],
]) {
  const code = readFileSync(new URL(file, import.meta.url), 'utf8');
  assert.doesNotMatch(code, binding, `${file} should not import constant binding`);
}
