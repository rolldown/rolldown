import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import './dist/main.js';

assert.deepEqual(globalThis.results, ['[a]']);
const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.doesNotMatch(code, /unused-|__esm|LazyHeavy/);
