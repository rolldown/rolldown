import assert from 'node:assert/strict';

globalThis.loadAll().then(([dep, depCjs, page]) => {
  assert.deepStrictEqual([dep.value, depCjs.value, page.value], ['v2', 'v2', 'v2']);
  globalThis.__chunk_import_after_edit = true;
});

import.meta.hot.accept();
