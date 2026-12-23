import assert from 'node:assert/strict';

for (let local = () => {}; ;) {
  assert.equal(local.name, 'local');
  break;
}
