import assert from 'node:assert/strict';
import { early, loadOther, loadWasm, wasm } from './dist/main.js';

assert.ok(wasm instanceof WebAssembly.Module);
assert.equal(await early, wasm);
assert.equal(await loadWasm(), wasm);
assert.equal(await (await loadOther()).loadWasm(), wasm);
