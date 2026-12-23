import assert from 'node:assert';

process.on('beforeExit', (code) => {
  if (code !== 0) return;
  assert.strictEqual(require('./mid.cjs').get(), 'v2');
});
