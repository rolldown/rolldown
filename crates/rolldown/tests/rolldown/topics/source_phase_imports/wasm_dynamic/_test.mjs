import assert from 'node:assert/strict';
import { loadWasm } from './dist/main.js';

const wasm = await loadWasm();
assert.ok(wasm instanceof WebAssembly.Module);
assert.equal(new WebAssembly.Instance(wasm).exports.add(1, 2), 3);
