import assert from 'node:assert/strict';

globalThis.__12599_used_log = [];
const { loadPage } = await import('./dist/main.js');

assert.equal(await loadPage('home'), '[hi]');
assert.deepEqual(globalThis.__12599_used_log, ['home page']);

await loadPage('admin');
assert.deepEqual(globalThis.__12599_used_log, ['home page', '[admin page]']);
