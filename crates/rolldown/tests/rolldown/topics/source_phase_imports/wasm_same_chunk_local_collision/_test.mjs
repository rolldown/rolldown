import assert from 'node:assert/strict';
import { loadFromCjs, loadNested, staticWasm } from './dist/main.js';

assert.ok(staticWasm instanceof WebAssembly.Module);
assert.equal(await loadNested(), staticWasm);
assert.equal(await loadFromCjs(), staticWasm);
