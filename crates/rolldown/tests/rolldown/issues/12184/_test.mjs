import assert from 'node:assert/strict';
import { dynamicNamespace, loadCounter, staticNamespace } from './dist/main.js';

assert.strictEqual(dynamicNamespace, staticNamespace);
assert.strictEqual(await loadCounter(), staticNamespace);
assert.deepEqual(Object.keys(dynamicNamespace), ['count', 'increment']);
staticNamespace.increment();
assert.equal(dynamicNamespace.count, 1);
