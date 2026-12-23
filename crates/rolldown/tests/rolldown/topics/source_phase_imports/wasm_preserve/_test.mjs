import assert from 'node:assert/strict';
import { first, loadShadowed, loadWasm, wasm, wasmFromDep } from './dist/main.js';

assert.ok(wasm instanceof WebAssembly.Module);
assert.equal(first, wasm);
assert.equal(wasmFromDep, wasm);
assert.equal(new WebAssembly.Instance(wasm).exports.add(1, 2), 3);
assert.equal(await loadWasm(), wasm);
const [shadowed, loaded] = loadShadowed('shadowed');
assert.equal(shadowed, 'shadowed');
assert.equal(await loaded, wasm);
