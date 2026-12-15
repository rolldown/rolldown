import { read } from './order.mjs';
import assert from 'node:assert/strict';

globalThis.phase = 'ready';
assert.deepEqual(read(), [undefined, 'seeded', 'middle']);
