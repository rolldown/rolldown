import assert from 'node:assert';
import './shim.js';

import.meta.hot.accept('./shim.js', () => {});

process.on('beforeExit', (code) => {
  if (code !== 0) return;
  assert.deepStrictEqual(globalThis.__lazy_export_factories, {
    data: { locale: 'de' },
    locale: 'de',
    note: 'hallo',
  });
});
