import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

globalThis.cjsRetryReady = false;
globalThis.cjsRetryAttempts = 0;

const load = createRequire(import.meta.url)('./dist/main.js');
assert.throws(load, { message: 'not ready' });
assert.throws(load, { message: 'not ready' });

globalThis.cjsRetryReady = true;
const loaded = load();
assert.deepEqual(loaded, { attempt: 3 });
assert.equal(load(), loaded);
assert.equal(globalThis.cjsRetryAttempts, 3);
