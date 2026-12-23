import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const hello = require('./dist/hello.cjs');
const { hello: reexported } = require('./dist/main.cjs');
const { getStatic, getDynamic } = require('./dist/consumer.cjs');

assert.equal(typeof hello, 'function');
assert.deepEqual(Object.keys(hello), []);
const expectSymbols = globalThis.__configName !== 'no-symbols';
for (const ns of [reexported, getStatic(), await getDynamic()]) {
  assert.equal(ns.default, hello);
  assert.equal(ns.default(), 'hello');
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
