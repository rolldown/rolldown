import assert from 'node:assert/strict';

globalThis.loadQ().then(
  (q) => assert.fail(`q.js ran with ${q.qv}`),
  (error) => {
    assert.strictEqual(error.message, 'No factory registered for module x.js');
    globalThis.__async_importer_pulled_then_dep_edited = true;
  },
);

import.meta.hot.accept();
