import assert from 'node:assert/strict';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import vm from 'node:vm';

const require = createRequire(import.meta.url);
const configName = globalThis.__configName ?? 'default';
const isCjs = configName.startsWith('cjs');
const isIife = configName === 'iife';
const expectSymbols = !configName.endsWith('no-symbols');

function assertModuleTag(ns, expected, fallbackTag = 'Object') {
  assert.equal(
    Object.prototype.toString.call(ns),
    expected ? '[object Module]' : `[object ${fallbackTag}]`,
  );
  if (expected) {
    assert.deepEqual(Object.getOwnPropertyDescriptor(ns, Symbol.toStringTag), {
      value: 'Module',
      writable: false,
      enumerable: false,
      configurable: false,
    });
  } else {
    assert.equal(Object.getOwnPropertyDescriptor(ns, Symbol.toStringTag), undefined);
  }
  assert.equal(Object.getOwnPropertyDescriptor({ ...ns }, Symbol.toStringTag), undefined);
  assert.equal(
    Object.getOwnPropertyDescriptor(Object.assign({}, ns), Symbol.toStringTag),
    undefined,
  );
}

let main;
if (isIife) {
  const code = fs.readFileSync(path.join(import.meta.dirname, 'dist', 'main.js'), 'utf8');
  main = vm.runInThisContext(
    `(extNs, extShim, extMixed, extDyn, extDefaultOnly) => {\n${code}\nreturn bundle;\n}`,
  )(
    require('ext-ns'),
    require('ext-shim'),
    require('ext-mixed'),
    require('ext-dyn'),
    require('ext-default-only'),
  );
} else if (isCjs) {
  main = require('./dist/main.js');
} else {
  main = await import('./dist/main.js');
}

// Dynamic import() of bundled CommonJS (separate chunk and shared/merged chunk)
const dynOnlyNs = await main.loadDynOnly();
assert.equal(dynOnlyNs.a, 1);
assert.deepEqual(dynOnlyNs.default, { a: 1 });
assertModuleTag(dynOnlyNs, expectSymbols);

const dynSharedNs = await main.loadDynShared();
assert.equal(dynSharedNs.value, 2);
assert.equal(main.dynSharedValue, 2);
assertModuleTag(dynSharedNs, expectSymbols);

// Static import * as / export * as / merged default+ns / OrderCjsCarrier
assert.equal(main.staticNs.s, 'static');
assertModuleTag(main.staticNs, expectSymbols);

assert.equal(main.reexportedNs.r, 'reexport');
assertModuleTag(main.reexportedNs, expectSymbols);

assert.deepEqual(main.mergedDefault, { m: 'merged' });
assert.equal(main.mergedNs.m, 'merged');
assertModuleTag(main.mergedNs, expectSymbols);

assert.equal(main.carrierNs.c, 'carrier');
assertModuleTag(main.carrierNs, expectSymbols);

// Custom-prototype CJS exports (Map): namespace shadows Map.prototype[Symbol.toStringTag],
// while .default remains the original Map instance.
assertModuleTag(main.mapNs, expectSymbols, 'Map');
assert.equal(Object.prototype.toString.call(main.mapNs.default), '[object Map]');
assert.equal(main.mapNs.default.get('k'), 'v');

// Default-only and export * values still work
assert.deepEqual(main.defaultOnly, { d: 'default-only' });
assert.equal(main.starWrapper.starProp, 'from-export-star');
assertModuleTag(main.starWrapper, expectSymbols);
assert.deepEqual(main.extDefaultOnly, { only: 'default' });
assert.deepEqual(main.extShimDefault, { sh: 'ext-shim' });
assert.equal(main.getExtMixedNodeDefault().x, 1);
assert.equal(
  main.extMixedPlainDefault,
  isCjs || isIife ? 'mixed-default' : main.getExtMixedNodeDefault(),
);

// External CJS namespaces (Rolldown wraps these in CJS/IIFE; native Node ESM handles ESM)
const expectExtTag = isCjs || isIife ? expectSymbols : true;
assert.equal(main.extNs.e, 'ext-ns');
assertModuleTag(main.extNs, expectExtTag);
assert.equal(main.extReexportedNs.e, 'ext-ns');
assertModuleTag(main.extReexportedNs, expectExtTag);
assert.equal(main.extShimNs.sh, 'ext-shim');
assertModuleTag(main.extShimNs, expectExtTag);
assert.equal(main.extMixedNs.x, 1);
assertModuleTag(main.extMixedNs, expectExtTag);

if (!isIife) {
  const extDynNs = await main.loadExtDyn();
  assert.equal(extDynNs.dyn, 'ext-dyn');
  assertModuleTag(extDynNs, expectExtTag);

  const extDynExprNs = await main.loadExtDynExpr('ext-dyn');
  assert.equal(extDynExprNs.dyn, 'ext-dyn');
  assertModuleTag(extDynExprNs, expectExtTag);
}

// Negative control: default-only imports and export * omit bit 2 in emitted code
if (configName === 'default' || configName === 'cjs') {
  const file = path.join(import.meta.dirname, 'dist', 'main.js');
  const code = fs.readFileSync(file, 'utf8');
  assert.match(code, /__toESM\(require_default_only\(\)\)/);
  assert.match(
    code,
    /__reExport\([^,]+,\s*\/\* @__PURE__ \*\/ (?:\w+\.)?__toESM\(require_export_star_target\(\)\)\)/,
  );
  if (isCjs) {
    assert.match(code, /ext_default_only\s*=\s*(?:\w+\.)?__toESM\(ext_default_only\);/);
    // Dropped `.mjs` shim with no live Node ESM reader: suppressed to a single tagged plain binding
    assert.match(code, /ext_shim\s*=\s*(?:\w+\.)?__toESM\(ext_shim,\s*2\);/);
    assert.doesNotMatch(code, /__toESM\(ext_shim,\s*[13]\)/);
    // Mixed-mode chunk: Node reader uses default-only (1, no tag), non-Node reader uses plain (2, tagged)
    assert.match(code, /let\s+ext_mixed\$?\d+\s*=\s*(?:\w+\.)?__toESM\(ext_mixed,\s*1\);/);
    assert.match(code, /ext_mixed\s*=\s*(?:\w+\.)?__toESM\(ext_mixed,\s*2\);/);
  }
}
