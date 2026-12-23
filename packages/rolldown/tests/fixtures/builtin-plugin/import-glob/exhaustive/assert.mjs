import assert from 'node:assert';
import { modules1, modules2 } from './dist/main';

// `.dot` is written out, so it is matched without `exhaustive` too, as in vite.
assert.deepStrictEqual(Object.keys(modules1), ['./.dot/b.ts']);

modules2['./node_modules/a.js']().then((m) => {
  assert.strictEqual(m.default, 'a');
});

modules2['./.dot/b.ts']().then((m) => {
  assert.strictEqual(m.default, 'b');
});
