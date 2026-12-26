import assert from 'node:assert/strict';

import('./d.js').then(async (d) => {
  assert.equal(d.foo(), 'dep');
  assert.equal((await d.load()).value, 'm');
});
