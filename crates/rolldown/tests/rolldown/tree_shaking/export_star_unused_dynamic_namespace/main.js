// Nothing reads the namespace of `lib`, so `lib/unused.js` is not loaded and no `__reExport` stays.
import { own } from './lib/index.js';
import { value } from './effect/index.js';
import assert from 'node:assert';

assert.strictEqual(own(), 'own');
assert.strictEqual(value(), 'value');
// `effect/dep.cjs` has side effects, so it still runs.
assert.strictEqual(globalThis.effectRuns, 1);
