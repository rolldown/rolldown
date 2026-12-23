import assert from 'node:assert/strict';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import vm from 'node:vm';

const require = createRequire(import.meta.url);
const configName = globalThis.__configName ?? 'default';
const expectSymbols = configName !== 'no-symbols';
const entryFile = path.join(import.meta.dirname, 'dist', 'main.js');
const code = fs.readFileSync(entryFile, 'utf8');

globalThis.__liveShimRan = 0;
const entry =
  configName === 'iife' || configName === 'umd'
    ? vm.runInNewContext(`${code}\nbundle;`, {
        providedExternal: require('ext'),
        providedDeadSingle: require('ext-dead-single'),
        providedDeadMixed: require('ext-dead-mixed'),
        providedLiveShim: require('ext-live-shim'),
        __liveShimRan: 0,
      })
    : require(entryFile);

const observed = entry.observe();
const expectedTag = expectSymbols ? '[object Module]' : '[object Object]';
const expectedDesc = expectSymbols
  ? { value: 'Module', writable: false, enumerable: false, configurable: false }
  : undefined;

assert.equal(observed.direct.value, 42);
assert.equal(observed.direct.namespace, expectedTag);
assert.deepEqual(
  observed.direct.descriptor ? { ...observed.direct.descriptor } : undefined,
  expectedDesc,
);
assert.equal(observed.direct.defaultValue, '[object Object]');

assert.equal(observed.deadSingle.defaultValue, '[object Object]');

assert.equal(observed.deadMixed.value, 2);
assert.equal(observed.deadMixed.namespace, expectedTag);
assert.deepEqual(
  observed.deadMixed.descriptor ? { ...observed.deadMixed.descriptor } : undefined,
  expectedDesc,
);
assert.equal(observed.deadMixed.defaultValue, '[object Object]');

assert.equal(observed.liveShim.value, 3);
assert.equal(observed.liveShim.shimRan, 1);
assert.equal(observed.liveShim.namespace, expectedTag);
assert.deepEqual(
  observed.liveShim.descriptor ? { ...observed.liveShim.descriptor } : undefined,
  expectedDesc,
);
assert.equal(observed.liveShim.defaultValue, '[object Object]');

assert.equal(observed.bundledDead.defaultValue, '[object Object]');

assert.equal(observed.bundledMixed.value, 11);
assert.equal(observed.bundledMixed.namespace, expectedTag);
assert.deepEqual(
  observed.bundledMixed.descriptor ? { ...observed.bundledMixed.descriptor } : undefined,
  expectedDesc,
);
assert.equal(observed.bundledMixed.defaultValue, '[object Object]');

if (configName === 'default' || configName === 'iife' || configName === 'umd') {
  assert.match(code, /let\s+ext\$?\d+\s*=\s*(?:\w+\.)?__toESM\(ext,\s*3\);/);
  assert.match(code, /ext\s*=\s*(?:\w+\.)?__toESM\(ext\);/);
  assert.doesNotMatch(code, /__toESM\(ext,\s*2\)/);

  assert.match(code, /ext_dead_single\s*=\s*(?:\w+\.)?__toESM\(ext_dead_single\);/);
  assert.doesNotMatch(code, /__toESM\(ext_dead_single,\s*[23]\)/);

  assert.match(code, /let\s+ext_dead_mixed\$?\d+\s*=\s*(?:\w+\.)?__toESM\(ext_dead_mixed,\s*3\);/);
  assert.match(code, /ext_dead_mixed\s*=\s*(?:\w+\.)?__toESM\(ext_dead_mixed\);/);
  assert.doesNotMatch(code, /__toESM\(ext_dead_mixed,\s*2\)/);

  assert.match(code, /let\s+ext_live_shim\$?\d+\s*=\s*(?:\w+\.)?__toESM\(ext_live_shim,\s*3\);/);
  assert.match(code, /ext_live_shim\s*=\s*(?:\w+\.)?__toESM\(ext_live_shim\);/);
  assert.doesNotMatch(code, /__toESM\(ext_live_shim,\s*2\)/);

  const bundledDeadSection = code.slice(
    code.indexOf('var import_bundled_getter'),
    code.indexOf('function readBundledDeadDefault'),
  );
  assert.match(
    bundledDeadSection,
    /var\s+import_bundled_getter\s*=\s*\/\* @__PURE__ \*\/\s*__toESM\(/,
  );
  assert.doesNotMatch(bundledDeadSection, /,\s*[23]\);/);
  assert.match(code, /__toESM\(require_bundled_mixed\(\),\s*3\)/);
  assert.match(code, /__toESM\(require_bundled_mixed\(\)\)/);
  assert.doesNotMatch(code, /__toESM\(require_bundled_mixed\(\),\s*2\)/);
}
