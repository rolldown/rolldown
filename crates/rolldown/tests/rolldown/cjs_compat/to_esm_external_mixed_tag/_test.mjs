import assert from 'node:assert/strict';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';

const require = createRequire(import.meta.url);
const configName = globalThis.__configName ?? 'default';
const expectSymbols = configName !== 'no-symbols';

function assertModuleTag(ns, expected) {
  assert.equal(
    Object.prototype.toString.call(ns),
    expected ? '[object Module]' : '[object Object]',
  );
  assert.deepEqual(
    Object.getOwnPropertyDescriptor(ns, Symbol.toStringTag),
    expected
      ? { value: 'Module', writable: false, enumerable: false, configurable: false }
      : undefined,
  );
}

const entry = (bundleName) => require(`./dist/${bundleName}.js`);

// Shape 1: `.js` shim re-exporting external namespace, read via `shim.ext` in `.mjs` entry
// alongside a `.mjs` default import of the same external.
const shape1 = entry('shape1');
assert.equal(shape1.ns.v, 'a');
assert.equal(shape1.def.v, 'a');
assertModuleTag(shape1.ns, expectSymbols);
if (configName === 'default') {
  const code = fs.readFileSync(path.join(import.meta.dirname, 'dist', 'shape1.js'), 'utf8');
  assert.match(code, /let\s+ext_a\$?\d+\s*=\s*(?:\w+\.)?__toESM\(ext_a,\s*3\);/);
  assert.match(code, /ext_a\s*=\s*(?:\w+\.)?__toESM\(ext_a\);/);
}

// Shape 2: `export *` barrel re-exporting `.mjs` shim, barrel namespace object escapes in `.js`
// entry alongside a `.js` default import of the same external.
const shape2 = entry('shape2');
assert.equal(shape2.barrel.ext.v, 'b');
assert.equal(shape2.d.v, 'b');
assertModuleTag(shape2.barrel.ext, expectSymbols);
if (configName === 'default') {
  const code = fs.readFileSync(path.join(import.meta.dirname, 'dist', 'shape2.js'), 'utf8');
  assert.match(code, /ext_b\s*=\s*(?:\w+\.)?__toESM\(ext_b,\s*2\);/);
  assert.doesNotMatch(code, /__toESM\(ext_b,\s*3\)/);
}

// Shape 3: `export * as ns` shim, read via `shim.ns` in `.mjs` entry and via entry re-export
// (`referenced_symbols_by_entry_point_chunk`).
const shape3 = entry('shape3');
assert.equal(shape3.ns.v, 'c');
assert.equal(shape3.def.v, 'c');
assertModuleTag(shape3.ns, expectSymbols);

const shape3Reexport = entry('shape3-reexport');
assert.equal(shape3Reexport.ns.v, 'c');
assert.equal(shape3Reexport.def.v, 'c');
assertModuleTag(shape3Reexport.ns, expectSymbols);
if (configName === 'default') {
  const code = fs.readFileSync(
    path.join(import.meta.dirname, 'dist', 'shape3-reexport.js'),
    'utf8',
  );
  assert.match(code, /ext_c\s*=\s*(?:\w+\.)?__toESM\(ext_c,\s*2\);/);
  assert.doesNotMatch(code, /__toESM\(ext_c,\s*3\)/);
}

// Shape 4: live shim in separate chunk, `export *` barrel escapes in both `.js` and `.mjs` chunks
// alongside default-only imports of the same external, while a named-only chunk stays unwrapped.
const keep = entry('keep');
assert.equal(typeof keep.keep, 'number');

const barrelJs = entry('barrel-js');
assert.equal(barrelJs.barrel.ext.v, 'd');
assert.equal(barrelJs.d.v, 'd');
assertModuleTag(barrelJs.barrel.ext, expectSymbols);

const barrelMjs = entry('barrel-mjs');
assert.equal(barrelMjs.barrel.ext.v, 'd');
assert.equal(barrelMjs.d.v, 'd');
assertModuleTag(barrelMjs.barrel.ext, expectSymbols);

if (configName === 'preserve-modules' || configName === 'preserve-modules-live') {
  const liveShimD = entry('live-shim-d');
  assert.equal(liveShimD.ext.v, 'd');
  assertModuleTag(liveShimD.ext, expectSymbols);
}

const namedD = entry('named-d');
assert.equal(namedD.v, 'd');
if (configName === 'default') {
  const code = fs.readFileSync(path.join(import.meta.dirname, 'dist', 'named-d.js'), 'utf8');
  assert.doesNotMatch(code, /__toESM/);
}

// Negative control: mixed-mode default-only external keeps both bindings untagged (no bit 2).
const defaultMixed = entry('default-mixed');
assert.equal(defaultMixed.getPlainDefault(), 'plain-default');
assert.equal(defaultMixed.getNodeDefault().v, 'dm');
if (configName === 'default') {
  const code = fs.readFileSync(path.join(import.meta.dirname, 'dist', 'default-mixed.js'), 'utf8');
  assert.match(
    code,
    /let\s+ext_default_mixed\$?\d+\s*=\s*(?:\w+\.)?__toESM\(ext_default_mixed,\s*1\);/,
  );
  assert.match(code, /ext_default_mixed\s*=\s*(?:\w+\.)?__toESM\(ext_default_mixed\);/);
  assert.doesNotMatch(code, /__toESM\(ext_default_mixed,\s*[23]\)/);
}
