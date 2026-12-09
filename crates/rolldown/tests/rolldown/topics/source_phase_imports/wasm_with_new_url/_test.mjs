import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { url, wasm } from './dist/main.js';

assert.ok(wasm instanceof WebAssembly.Module);
const fromUrl = new WebAssembly.Module(readFileSync(new URL(url)));
assert.equal(new WebAssembly.Instance(fromUrl).exports.add(1, 2), 3);
