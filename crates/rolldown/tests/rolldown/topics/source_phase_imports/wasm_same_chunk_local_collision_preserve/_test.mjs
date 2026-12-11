import assert from 'node:assert/strict';
import { loadNested, original } from './dist/main.js';

assert.ok(original instanceof WebAssembly.Module);
assert.equal(await loadNested(), original);
