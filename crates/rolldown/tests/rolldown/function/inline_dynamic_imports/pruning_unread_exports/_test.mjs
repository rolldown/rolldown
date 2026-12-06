import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { eager, load } from './dist/main.js';

assert.equal(eager(), 'abLIVE');
assert.equal(await load(), 'abLIVE');
const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.ok(!code.includes('UNREAD_MESSAGE'), 'prunes the unread namespace member');
