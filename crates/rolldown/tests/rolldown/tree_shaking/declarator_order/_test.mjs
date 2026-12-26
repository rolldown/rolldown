import assert from 'node:assert/strict';

for (const entry of ['main', 'second', 'local']) {
  await assert.rejects(import(`./dist/${entry}.js`), ReferenceError);
}
