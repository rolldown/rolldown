import assert from 'node:assert/strict';

import('./route.js').then(async (pulled) => {
  const loaded = await globalThis.loadRoute();
  assert.strictEqual(loaded.instance, pulled.instance);
  globalThis.__chunk_import_after_load_dynamic = true;
});

import.meta.hot.accept();
