import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const hello = require('./dist/hello.cjs');
const { hello: reexported } = require('./dist/main.cjs');
const { getStatic, getDynamic } = require('./dist/consumer.cjs');

assert.equal(typeof hello, 'function');
assert.deepEqual(Object.keys(hello), []);
for (const ns of [reexported, getStatic()]) {
  assert.equal(ns.default(), 'hello');
  assert.equal(ns[Symbol.toStringTag], 'Module');
  assert.deepEqual(Object.getOwnPropertySymbols({ ...ns }), []);
}
assert.equal((await getDynamic()).default(), 'hello');
