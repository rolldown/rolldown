import assert from 'node:assert/strict';
import { pending } from './early.js';
import source wasm from './add.wasm';

assert.ok(wasm instanceof WebAssembly.Module);
assert.equal(await pending, wasm);
