import assert from 'node:assert';
import './routes.js';

assert.deepStrictEqual(globalThis.__routes, ['settings']);

process.on('beforeExit', (code) => {
  if (code !== 0) return;
  assert.deepStrictEqual(
    globalThis.__routes,
    ['about'],
    'step 0 (rename settings.js to about.js) should have re-run routes.js',
  );
});
