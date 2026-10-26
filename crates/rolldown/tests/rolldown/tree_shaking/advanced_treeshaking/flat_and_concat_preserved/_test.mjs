import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_concat_getter',
  'LIVE_flat_getter',
  'LIVE_flat_depth',
  'LIVE_concat_proxy',
]);
