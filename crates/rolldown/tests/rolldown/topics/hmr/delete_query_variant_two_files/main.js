import assert from 'node:assert';
import './app.js';

process.on('beforeExit', (code) => {
  if (code !== 0) return;
  assert.strictEqual(
    globalThis.__delete_query_variant_two_files_app_reran,
    true,
    'step 0 (drop the import and delete a.js and b.js) should have re-run app.js',
  );
});
