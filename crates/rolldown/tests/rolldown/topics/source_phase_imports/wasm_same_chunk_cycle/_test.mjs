import assert from 'node:assert/strict';
import { p, wasm } from './dist/main.js';

assert.ok(wasm instanceof WebAssembly.Module);
assert.equal(await p, wasm);
assert.equal(new WebAssembly.Instance(await p).exports.add(1, 2), 3);
