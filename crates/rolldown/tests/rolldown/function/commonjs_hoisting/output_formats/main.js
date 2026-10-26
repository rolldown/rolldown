import assert from 'node:assert';
import m, { a, f } from './mod.cjs';
import * as ns from './mod.cjs';

assert.strictEqual(a, 1);
assert.strictEqual(f(), 'f');
// `f` never reads `this`, so a call through the default import or the namespace can call the
// binding.
assert.strictEqual(m.f(), 'f');
assert.strictEqual(ns.f(), 'f');
assert.strictEqual(m.obj.x, 3);
assert.strictEqual(ns.obj.x, 3);

export { a, f };
export { value } from './other.cjs';
