import assert from 'node:assert';

process.on('beforeExit', (code) => {
  if (code !== 0) return;
  assert.strictEqual(require('./a.js').get(), 'a:v2');
});
