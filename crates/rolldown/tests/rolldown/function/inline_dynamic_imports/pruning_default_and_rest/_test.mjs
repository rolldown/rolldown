import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { load } from './dist/main.js';

assert.deepEqual(await load(), ['MISSING', 'LIVE', 'DEAD']);
const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.ok(!code.includes('UNREAD_DEFAULT'), 'prunes the unused constant getter');
