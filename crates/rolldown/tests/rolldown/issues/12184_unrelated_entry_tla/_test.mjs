import assert from 'node:assert/strict';
import { loadCounter, staticNamespace } from './dist/main.js';
import { ready } from './dist/second.js';

assert.equal(ready, true);
const dynamicNamespace = await loadCounter();
assert.strictEqual(dynamicNamespace, staticNamespace);
assert.strictEqual(await loadCounter(), dynamicNamespace);
assert.deepEqual(Object.keys(dynamicNamespace), ['count', 'increment']);
assert.equal(dynamicNamespace.count, 0);
staticNamespace.increment();
assert.equal(dynamicNamespace.count, 1);
