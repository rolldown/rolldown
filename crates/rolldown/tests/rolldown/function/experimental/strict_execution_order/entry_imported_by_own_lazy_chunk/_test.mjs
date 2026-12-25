import assert from 'node:assert';
import { loaded } from './dist/main.js';

assert.strictEqual(await loaded, 'shared');
assert.deepStrictEqual(globalThis.__events, ['main', 'lazy']);
