import assert from 'node:assert/strict';

import('./d.js').then(async (d) => {
  assert.deepEqual(
    Object.keys(d).filter((key) => key.startsWith('x')),
    ['x'],
  );
  assert.equal((await import('./e.js')).value, d.x);
});
