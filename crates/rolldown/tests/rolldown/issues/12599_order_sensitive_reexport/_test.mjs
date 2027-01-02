import assert from 'node:assert/strict';

globalThis.__12599_order_log = [];
const { loadHome, loadAdmin } = await import('./dist/main.js');

await loadHome();
assert.deepEqual(globalThis.__12599_order_log, ['home']);

await loadAdmin();
assert.deepEqual(globalThis.__12599_order_log, ['home', 'admin:1']);
