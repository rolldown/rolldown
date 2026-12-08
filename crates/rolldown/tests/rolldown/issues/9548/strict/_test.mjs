import assert from 'node:assert/strict';

globalThis.log = [];
const timer = setTimeout(() => {
  throw new Error('The cycle did not finish evaluating');
}, 5000);

try {
  await import('./dist/main.js');
  await globalThis.loadB;
  assert.deepEqual(log, ['pause start', 'b', 'pause end', 'main ready', 'dyn ready']);
} finally {
  clearTimeout(timer);
}
