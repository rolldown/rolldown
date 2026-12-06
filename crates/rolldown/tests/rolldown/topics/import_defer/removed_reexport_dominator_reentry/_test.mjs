import assert from 'node:assert/strict';
import './dist/main.js';

assert.deepEqual(globalThis.log, ['f reads TypeError', 'main t1']);
delete globalThis.log;
delete globalThis.readT2;
