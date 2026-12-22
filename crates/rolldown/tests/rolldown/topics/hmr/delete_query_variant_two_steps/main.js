import assert from 'node:assert';
import './app.js';

process.on('beforeExit', (code) => {
  if (code !== 0) return;
  assert.strictEqual(
    globalThis.__delete_query_variant_two_steps_app_reran,
    true,
    'step 0 (drop the import and delete route.js) should have re-run app.js',
  );
});
