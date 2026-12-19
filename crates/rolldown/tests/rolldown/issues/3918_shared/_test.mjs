import assert from 'node:assert/strict';
import { readdirSync } from 'node:fs';
import * as main from './dist/main.js';
import * as second from './dist/second.js';

assert.equal(main.Symbol, 'local');
const ns = await main.load();
assert.equal(ns[Symbol.toStringTag], 'Module');
assert.equal(second.ns[Symbol.toStringTag], 'Module');
assert.equal(second.ns, await second.load());
assert.notEqual(ns, second.ns);
assert.equal(await main.shared(), await second.shared());
assert.equal(globalThis.runs, undefined);
await main.effect();
await main.effect();
assert.equal(globalThis.runs, 1);
// The two private imports must not introduce an eager, shared runtime chunk.
assert.deepEqual(
  readdirSync(new URL('./dist/', import.meta.url))
    .filter((file) => file.endsWith('.js'))
    .sort(),
  ['effect.js', 'main.js', 'second.js', 'shared.js'],
);
