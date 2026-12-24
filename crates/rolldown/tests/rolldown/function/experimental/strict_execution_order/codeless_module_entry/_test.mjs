import assert from 'node:assert';
import { load } from './dist/main.js';

globalThis.__events = [];
assert.strictEqual((await load('a')).a(), 'a');
assert.strictEqual((await load('b')).b(), 'b');
await import('./dist/empty.js');
assert.deepStrictEqual(globalThis.__events, ['a', 'b']);
