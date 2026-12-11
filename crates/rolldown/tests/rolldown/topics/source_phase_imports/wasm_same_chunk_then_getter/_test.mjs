import assert from 'node:assert';
import { events, result, wasm } from './dist/main.js';

const resolved = await result;
assert.strictEqual(resolved, wasm);
assert.strictEqual(events[0], 'caller-finished');
assert.strictEqual(events[1], 'setup-finished');
assert.ok(events.slice(2).includes('ready'));
assert.ok(!events.includes('early'));
