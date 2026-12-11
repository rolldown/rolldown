import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';

globalThis.fetch = async (url) =>
  new Response(await readFile(new URL(url)), { headers: { 'content-type': 'application/wasm' } });

const { loadWasm } = await import('./dist/main.js');
const wasm = await loadWasm();
assert.ok(wasm instanceof WebAssembly.Module);
assert.equal(new WebAssembly.Instance(wasm).exports.add(1, 2), 3);
