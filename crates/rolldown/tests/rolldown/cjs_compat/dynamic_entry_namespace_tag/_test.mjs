import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import * as path from 'node:path';

const require = createRequire(import.meta.url);
const main = require('./dist/main.cjs');

const configName = globalThis.__configName ?? '';
const expectSymbols = !configName.includes('no-symbols');
const isPreserveModules = configName.includes('preserve-modules');

function assertModuleTag(ns, expected) {
  assert.equal(ns.__esModule, undefined);
  if (expected) {
    assert.equal(Object.prototype.toString.call(ns), '[object Module]');
    assert.equal(ns[Symbol.toStringTag], 'Module');
    assert.deepEqual(Object.getOwnPropertyDescriptor(ns, Symbol.toStringTag), {
      value: 'Module',
      writable: false,
      enumerable: false,
      configurable: false,
    });
  } else {
    assert.equal(Object.prototype.toString.call(ns), '[object Object]');
    assert.equal(ns[Symbol.toStringTag], undefined);
    assert.equal(Object.getOwnPropertyDescriptor(ns, Symbol.toStringTag), undefined);
  }
}

// Entry chunk still gets __esModule (and Symbol.toStringTag when enabled).
assert.equal(main.__esModule, true);
assert.equal(
  Object.prototype.toString.call(main),
  expectSymbols ? '[object Module]' : '[object Object]',
);

// Default-only dynamic entry
const defaultNs = await main.loadDefault();
assert.equal(defaultNs.default, 1);
assert.deepEqual({ ...defaultNs }, { default: 1 });
assertModuleTag(defaultNs, expectSymbols);
if (isPreserveModules) {
  assert.equal(require('./dist/lazy-default.cjs'), 1);
}

// Named dynamic entry (also shadowing Symbol at top level)
const namedNs = await main.loadNamed();
assert.equal(namedNs.a, 1);
assert.equal(namedNs.Symbol, 'shadow');
assert.deepEqual({ ...namedNs }, { a: 1, Symbol: 'shadow' });
assertModuleTag(namedNs, expectSymbols);

// External `export *` dynamic entry
const externalStarNs = await main.loadExternalStar();
assert.equal(externalStarNs.sep, path.sep);
assertModuleTag(externalStarNs, expectSymbols);

// Empty ESM dynamic entry (no exports -> no marker)
globalThis.__emptyDynamicEntryLoaded = false;
const emptyNs = await main.loadEmpty();
assert.equal(globalThis.__emptyDynamicEntryLoaded, true);
assert.deepEqual(Object.keys(emptyNs), []);
assertModuleTag(emptyNs, false);

// CommonJS dynamic entry (CJS chunk itself has no Symbol.toStringTag marker)
const cjsNs = await main.loadCjs();
assert.deepEqual(cjsNs.default, { a: 1 });
assert.equal(cjsNs.a, 1);
const rawCjsChunk = require('./dist/lazy-cjs.cjs');
assert.equal(Object.getOwnPropertyDescriptor(rawCjsChunk, Symbol.toStringTag), undefined);
assert.equal(rawCjsChunk.__esModule, undefined);
