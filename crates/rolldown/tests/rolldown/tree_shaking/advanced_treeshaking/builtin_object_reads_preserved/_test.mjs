import assert from 'node:assert';

const { rejected } = await import('./dist/main.js');
assert.deepStrictEqual(await rejected, [true, true, true, true]);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_shadowed_getter',
  'LIVE_shadowed_getter',
  'LIVE_shadowed_getter',
  'LIVE_default',
  'LIVE_key',
]);
