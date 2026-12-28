import assert from 'node:assert/strict';
import fs from 'node:fs';
import { read } from './dist/main.js';

assert.deepEqual(read(), ['writer', 'chained', true]);
assert.ok(!fs.readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8').includes('dropped'));
