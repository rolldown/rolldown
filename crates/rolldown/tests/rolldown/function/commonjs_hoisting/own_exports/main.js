import assert from 'node:assert';
import * as ns from './mod.cjs';
import { count, describe, increment, init, late, never, ready } from './mod.cjs';

assert.strictEqual(count, 0);
assert.strictEqual(ready, true);
// A write that does not run leaves the binding `undefined`, so its constant is not inlined.
assert.strictEqual(never, undefined);
assert.strictEqual(ns.never, undefined);
assert.strictEqual(late, undefined);
// The imports are live bindings, so they also read an export that a function writes later. This is
// a known difference. See internal-docs/commonjs-hoisting/design.md.
init();
assert.strictEqual(late, 'late');
assert.strictEqual(ns.late, 'late');
assert.strictEqual(increment(2), 2);
assert.strictEqual(count, 2);
assert.strictEqual(describe(), 'n2');
