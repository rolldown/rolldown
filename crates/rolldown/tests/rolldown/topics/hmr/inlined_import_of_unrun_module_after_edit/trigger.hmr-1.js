import assert from 'node:assert/strict';

globalThis.loadX().then((x) => {
  assert.strictEqual(x.xv, 'x:d2');
  globalThis.__inlined_import_of_unrun_module_after_edit = true;
});

import.meta.hot.accept();
