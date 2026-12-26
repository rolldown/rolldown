import assert from 'node:assert/strict';
import fs from 'node:fs';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const hello = require('./dist/hello.cjs');
const selfFn = require('./dist/self.cjs');
const main = require('./dist/main.cjs');

assert.equal(typeof hello, 'function');
assert.equal(typeof selfFn, 'function');
assert.deepEqual(main.Symbol, { toStringTag: 'top-level' });
assert.deepEqual(main.cjsCaller.getSymbol(), { toStringTag: 'cjs-local' });
main.cjsCaller.setSymbol({ toStringTag: 'cjs-updated' });
assert.deepEqual(main.cjsCaller.getSymbol(), { toStringTag: 'cjs-updated' });

const shadowed = main.getDynamicShadowed({ toStringTag: 'param' });
assert.deepEqual(shadowed.localSymbol, { toStringTag: 'param' });

const expectSymbols = globalThis.__configName !== 'no-symbols';
if (!expectSymbols) {
  for (const file of ['main.cjs', 'self.cjs', 'hello.cjs', 'freeze_shim.cjs']) {
    const code = fs.readFileSync(new URL(`./dist/${file}`, import.meta.url), 'utf8');
    assert.equal(
      code.includes('Symbol.toStringTag'),
      false,
      `${file} should not reference Symbol.toStringTag`,
    );
  }
}

function assertNamespace(ns, expectedDefault) {
  assert.equal(ns.default, expectedDefault);
  assert.equal(Object.getPrototypeOf(ns), null);
  assert.equal(Object.isFrozen(ns), true);
  if (expectSymbols) {
    assert.equal(ns[Symbol.toStringTag], 'Module');
    assert.equal(Object.prototype.toString.call(ns), '[object Module]');
    assert.deepEqual(Object.getOwnPropertyDescriptor(ns, Symbol.toStringTag), {
      value: 'Module',
      writable: false,
      enumerable: false,
      configurable: false,
    });
    assert.deepEqual(Object.getOwnPropertySymbols({ ...ns }), []);
  } else {
    assert.equal(ns[Symbol.toStringTag], undefined);
    assert.equal(Object.prototype.toString.call(ns), '[object Object]');
    assert.deepEqual(Object.getOwnPropertySymbols(ns), []);
  }
}

assertNamespace(await shadowed.ns, hello);
assertNamespace(await main.cjsCaller.getDynamic(), hello);
assertNamespace(await selfFn(), selfFn);

const origFreeze = Object.freeze;
globalThis.__freezeEvents = [];
try {
  const ns = await main.loadFreezeShim();
  assert.deepEqual(globalThis.__freezeEvents, ['dep']);
  assert.equal(Object.isExtensible(ns), false);
  assertNamespace(ns, 42);
} finally {
  Object.freeze = origFreeze;
  delete globalThis.__freezeEvents;
}
