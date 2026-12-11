import assert from 'node:assert/strict';
import { loadInShared, wasm } from './dist/entry1.js';
import { wasm as wasm2 } from './dist/entry2.js';
import { loadInOther } from './dist/other.js';

assert.ok(wasm instanceof WebAssembly.Module);
assert.equal(wasm2, wasm);
assert.equal(await loadInShared(), wasm);
assert.equal(await loadInOther(), wasm);
assert.equal(new WebAssembly.Instance(await loadInOther()).exports.add(1, 2), 3);
