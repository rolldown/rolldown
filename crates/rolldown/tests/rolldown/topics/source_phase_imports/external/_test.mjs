import assert from 'node:assert/strict';
import { add, loadWasm, wasm, wasmFromDep } from './dist/main.js';

assert.ok(wasm instanceof WebAssembly.Module);
assert.equal(wasmFromDep, wasm);
assert.equal(new WebAssembly.Instance(wasm).exports.add(1, 2), 3);
assert.equal(add(2, 3), 5);
// The runtime loads the external. Node.js 24 gives a new object for each import, so do not
// compare the identity.
const dynamicWasm = await loadWasm();
assert.ok(dynamicWasm instanceof WebAssembly.Module);
assert.equal(new WebAssembly.Instance(dynamicWasm).exports.add(1, 2), 3);
