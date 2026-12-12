import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';

// Each entry first loads `owner.js` through an unranked dependency via a tree-shaken proxy
// (star namespace read, named `export * as ns` read, default `export * as default` read, or an
// intermediate side-effectful re-export hop), then imports `read.js`, then imports `E` through
// the kept `barrel.js`. The later barrel must not claim `owner.js` as redundant and move it
// behind `read.js`.
function runEntry(fileName) {
  const entry = JSON.stringify(new URL(`./dist/${fileName}`, import.meta.url).href);
  const script = `globalThis.log = []; const mod = await import(${entry}); const run = mod.run ?? mod.default?.run; console.log(JSON.stringify({ log: globalThis.log, value: run() }));`;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', script], { encoding: 'utf8' }),
  );
}

for (const [fileName, expectedValue] of [
  ['entry.js', [{ value: 'E' }, { value: 'E' }]],
  ['entry-named.js', [{ value: 'E' }, { value: 'E' }]],
  ['entry-default.js', [{ value: 'E' }, { value: 'E' }]],
  ['entry-chain.js', [{ value: 'L' }, { value: 'E' }]],
  ['entry-helper.js', [{ value: 'E' }, { value: 'E' }]],
]) {
  const { log, value } = runEntry(fileName);
  assert.deepEqual(log, ['owner', 'read:ready', 'barrel:E'], fileName);
  assert.deepEqual(value, expectedValue, fileName);
}
