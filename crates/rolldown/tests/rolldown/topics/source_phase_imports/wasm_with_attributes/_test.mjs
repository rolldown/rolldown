import assert from 'node:assert/strict';
import { wasm, wasmWithAttributes } from './dist/main.js';

assert.ok(wasm instanceof WebAssembly.Module);
assert.ok(wasmWithAttributes instanceof WebAssembly.Module);
// Different attributes give different modules.
assert.notEqual(wasm, wasmWithAttributes);
