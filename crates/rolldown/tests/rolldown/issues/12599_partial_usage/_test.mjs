import assert from 'node:assert/strict';

globalThis.__12599_partial_log = [];
const { loadPage } = await import('./dist/main.js');

assert.equal(await loadPage('home'), '(ok)');
assert.deepEqual(globalThis.__12599_partial_log, ['home page']);

await loadPage('admin');
assert.deepEqual(globalThis.__12599_partial_log, ['home page', '[admin page]']);
