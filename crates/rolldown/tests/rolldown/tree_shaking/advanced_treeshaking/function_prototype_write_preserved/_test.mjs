import assert from 'node:assert';

const { inherited } = await import('./dist/main.js');
assert.deepStrictEqual(await inherited, [true, true]);
assert.deepStrictEqual(globalThis.log, [
  'LIVE_late_setter',
  'LIVE_kind',
  'LIVE_alias_kind',
  'LIVE_prototype_read',
  'LIVE_arrow_setter',
  'LIVE_async_setter',
  'LIVE_method_setter',
  'LIVE_static_method_setter',
]);
