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

const entry =
  configName === 'iife' || configName === 'umd'
    ? vm.runInNewContext(`${code}\nbundle;`, { providedExternal: require('ext') })
    : require(entryFile);

const observed = entry.observe();
assert.equal(observed.value, 42);
assert.equal(observed.namespace, expectSymbols ? '[object Module]' : '[object Object]');
assert.deepEqual(
  observed.descriptor ? { ...observed.descriptor } : undefined,
  expectSymbols
    ? { value: 'Module', writable: false, enumerable: false, configurable: false }
    : undefined,
);
assert.equal(observed.defaultValue, '[object Object]');

if (configName === 'default' || configName === 'iife' || configName === 'umd') {
  assert.match(code, /let\s+ext\$?\d+\s*=\s*(?:\w+\.)?__toESM\(ext,\s*3\);/);
  assert.match(code, /ext\s*=\s*(?:\w+\.)?__toESM\(ext\);/);
  assert.doesNotMatch(code, /__toESM\(ext,\s*2\)/);
}
