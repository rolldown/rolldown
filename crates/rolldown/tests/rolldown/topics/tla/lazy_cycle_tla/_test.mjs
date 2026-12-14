import assert from 'node:assert';

await import('./dist/main.js');
// The dynamic import enters the cycle.
await globalThis.__lazyCycleTlaLoaded;
// Node runs `y` while `pause` is still waiting: the dependencies of `x` start concurrently.
assert.deepStrictEqual(globalThis.__lazyCycleTla, [
  'main',
  'y run',
  'pause done',
  'x run, y=y-ready',
]);
