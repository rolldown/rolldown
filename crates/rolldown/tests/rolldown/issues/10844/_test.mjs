import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { load, read } from './dist/main.js';

assert.equal(read(), '[hello]');
const first = await load();
assert.equal(first.read, read);
assert.equal(first, await load());
const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.doesNotMatch(code, /unused-goodbye|__esm/);
