import assert from 'node:assert';
import e1 from './dist/e1.js';
import e2 from './dist/e2.js';

assert.strictEqual(e1.ns.default.v, 1);
assert.strictEqual(e1.ns, globalThis.first);
assert.strictEqual(e2.ns, e1.ns);
assert.strictEqual(globalThis.other.name, 'import_x');
