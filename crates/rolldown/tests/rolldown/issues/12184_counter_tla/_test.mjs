import assert from 'node:assert/strict';
import { loadCounter, staticNamespace } from './dist/main.js';

const dynamicNamespace = await loadCounter();
assert.strictEqual(dynamicNamespace, staticNamespace);
assert.strictEqual(await loadCounter(), dynamicNamespace);
assert.deepEqual(Object.keys(dynamicNamespace), ['count', 'increment']);
assert.equal(dynamicNamespace.count, 0);
staticNamespace.increment();
assert.equal(dynamicNamespace.count, 1);
