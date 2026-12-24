import assert from 'node:assert/strict';

globalThis.loadA().then((a) => {
  assert.strictEqual(a.value, 'v2');
  globalThis.__chunk_import_of_grouped_module_after_edit = true;
});

import.meta.hot.accept();
