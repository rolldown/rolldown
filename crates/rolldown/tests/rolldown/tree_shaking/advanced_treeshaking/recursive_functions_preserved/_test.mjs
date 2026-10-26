import assert from 'node:assert';

import { done } from './dist/main.js';
assert.strictEqual(done, true);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_visit',
  'LIVE_mutual',
  'LIVE_returns',
  'LIVE_children',
  'LIVE_namespace',
  'LIVE_deep_getter',
  'LIVE_getter_cycle',
  'LIVE_class_cycle',
  'LIVE_hole',
  'LIVE_replay',
]);
