import assert from 'node:assert/strict';
import './dist/main.js';

assert.deepEqual(globalThis.log, ['f', 'main t1']);
delete globalThis.log;
