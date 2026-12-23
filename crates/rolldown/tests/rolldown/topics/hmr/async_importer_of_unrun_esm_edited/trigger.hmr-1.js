import assert from 'node:assert/strict';

globalThis.loadX().then(
  (x) => assert.fail(`x.js ran with ${x.xv}`),
  (error) => {
    assert.strictEqual(error.message, 'No factory registered for module dep.js');
    globalThis.__async_importer_of_unrun_esm_edited = true;
  },
);

import.meta.hot.accept();
