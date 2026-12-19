import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { load } from './dist/main.js';

const expected = ['early', ['early', 'early'], 'ready', 'ready', 'ready', 'hello'];
assert.deepEqual(load(), expected);
assert.deepEqual(load(), expected);
const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.doesNotMatch(code, /unused-label/);
