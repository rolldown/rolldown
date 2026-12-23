import assert from 'node:assert/strict';
import {
  loadAlias,
  loadIgnored,
  loadPage,
  loadPageWithComments,
  loadSource,
  loadWithAttributes,
  loadWithQuery,
  log,
} from './dist/main.js';

assert.deepStrictEqual(log, []);

const pageA = await loadPage('a');
assert.deepStrictEqual(log, []);

const pageAFromComments = await loadPageWithComments('a');
assert.strictEqual(pageAFromComments, pageA);
assert.deepStrictEqual(log, []);

const pageAFromAlias = await loadAlias('a');
assert.strictEqual(pageAFromAlias, pageA);
assert.deepStrictEqual(log, []);

const pageAQuery = await loadWithQuery('a');
assert.deepStrictEqual(log, []);

const jsonData = await loadWithAttributes('data');
assert.strictEqual(jsonData.default.name, 'json');
assert.deepStrictEqual(log, []);

// Reading a property evaluates only `a.js`, never `b.js`.
assert.strictEqual(pageA.name, 'A');
assert.deepStrictEqual(log, ['a']);

assert.strictEqual(pageAQuery.name, 'A-query');
assert.deepStrictEqual(log, ['a', 'a-query']);

await assert.rejects(loadPage('missing'), {
  message: 'Unknown variable dynamic import: ./pages/missing.js',
});

assert.ok(loadIgnored.toString().includes('@vite-ignore'));
assert.ok(!loadIgnored.toString().includes('_rolldown_dynamic_import_helper_default'));
assert.strictEqual(typeof loadSource, 'function');
