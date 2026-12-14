import assert from 'node:assert/strict';
import { loadWasm, wasm } from './dist/main.js';

assert.ok(wasm instanceof WebAssembly.Module);
assert.equal(new WebAssembly.Instance(wasm).exports.add(1, 2), 3);
assert.equal(await loadWasm(), wasm);
