import assert from 'node:assert/strict';

globalThis.__12599_log = [];
const { loadPage } = await import('./dist/main.js');

await loadPage('home');
assert.deepEqual(globalThis.__12599_log, ['home page']);

await loadPage('admin');
assert.deepEqual(globalThis.__12599_log, ['home page', '[admin page]']);
