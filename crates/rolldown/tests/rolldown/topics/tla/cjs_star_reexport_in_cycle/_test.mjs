import assert from 'node:assert';

globalThis.__cjsStarReexportOrder = [];
await import('./dist/main.js');
assert.deepStrictEqual(globalThis.__cjsStarReexportOrder, [
  'pause start',
  'dep',
  'leaf',
  'hub',
  'b sv true',
  'pause end',
  'a',
  'main',
]);
