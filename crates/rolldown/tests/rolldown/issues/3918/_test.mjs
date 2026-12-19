import assert from 'node:assert/strict';
import { readdirSync } from 'node:fs';
import { load, loadOther, result } from './dist/main.js';

assert.equal(await result, true);
const first = load();
const second = load();
assert.notEqual(first, second);
let settled = false;
first.then(() => {
  settled = true;
});
await Promise.resolve();
assert.equal(settled, false);
const ns = await first;
assert.equal(ns, await second);
assert.notEqual(ns, await loadOther());
assert.equal(Object.getPrototypeOf(ns), null);
assert.equal(Object.isFrozen(ns), true);
assert.deepEqual(Reflect.ownKeys(ns), [Symbol.toStringTag]);
assert.equal(ns[Symbol.toStringTag], 'Module');
assert.deepEqual({ ...ns }, {});
assert.deepEqual(
  readdirSync(new URL('./dist/', import.meta.url)).filter((file) => file.endsWith('.js')),
  ['main.js'],
);
