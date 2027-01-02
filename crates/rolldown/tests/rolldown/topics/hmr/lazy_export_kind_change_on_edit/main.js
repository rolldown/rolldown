import assert from 'node:assert';
import './shim.js';
import './feature.js';

import.meta.hot.accept(['./shim.js', './feature.js'], () => {});

process.on('beforeExit', (code) => {
  if (code !== 0) return;
  assert.deepStrictEqual(globalThis.__lazy_export_kind_change_on_edit, {
    shim: 'hallo',
    feature: 'hallo',
    featureBeforeNoteEdit: 'hello',
  });
});
