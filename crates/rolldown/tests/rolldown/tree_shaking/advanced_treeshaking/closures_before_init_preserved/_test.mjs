import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_alias: ReferenceError',
  'LIVE_spread: ReferenceError',
  'LIVE_static_block: ReferenceError',
  'LIVE_extends: ReferenceError',
  'LIVE_mutual: ReferenceError',
  'LIVE_var_early: undefined',
  'LIVE_var_loop',
  'LIVE_var_redeclared',
  'LIVE_top_closure: ReferenceError',
  'LIVE_top_class: ReferenceError',
]);
