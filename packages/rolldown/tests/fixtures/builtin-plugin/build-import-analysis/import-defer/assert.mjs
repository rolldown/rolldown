import assert from 'node:assert/strict';
import {
  loadConstantTemplate,
  loadDestructured,
  loadDynamicSpecifier,
  loadMember,
  loadNested,
  loadPlain,
  loadThenDeferred,
  loadThenDestructured,
  loadThenProp,
  log,
  tla,
} from './dist/main.js';

globalThis.__buildImportAnalysisDeferPreloads = [];
globalThis.__buildImportAnalysisDeferPreloadErrors = [];

assert.deepStrictEqual(log, ['tla:before', 'tla:after']);
assert.strictEqual(tla.ready, true);

const ns = await loadPlain();
assert.deepStrictEqual(log, ['tla:before', 'tla:after']);

assert.strictEqual(await loadThenProp(), undefined);
assert.deepStrictEqual(log, ['tla:before', 'tla:after']);

const nsFromThen = await loadThenDeferred();
assert.strictEqual(nsFromThen, ns);
assert.deepStrictEqual(log, ['tla:before', 'tla:after']);

const [nestedLib, nestedOther] = await loadNested();
assert.strictEqual(nestedLib, ns);
assert.deepStrictEqual(log, ['tla:before', 'tla:after']);

await assert.rejects(loadDestructured(), { message: 'eval-boom' });
assert.deepStrictEqual(globalThis.__buildImportAnalysisDeferPreloadErrors, []);

let rejectedCalled = false;
await assert.rejects(
  loadThenDestructured(() => {
    rejectedCalled = true;
    return 'caught';
  }),
  { message: 'eval-boom' },
);
assert.strictEqual(rejectedCalled, false);
assert.deepStrictEqual(globalThis.__buildImportAnalysisDeferPreloadErrors, []);

const receiver = await loadMember();
assert.strictEqual(receiver, ns);
assert.deepStrictEqual(log, ['tla:before', 'tla:after', 'lib']);

assert.strictEqual(nestedOther.bar, 200);
assert.deepStrictEqual(log, ['tla:before', 'tla:after', 'lib', 'other']);

assert.strictEqual(typeof loadDynamicSpecifier, 'function');
assert.ok(!loadDynamicSpecifier.toString().includes('__vitePreload'));

const constantTemplateMod = await loadConstantTemplate();
assert.strictEqual(constantTemplateMod.bar, 200);

const seenMarkers = new Set(globalThis.__buildImportAnalysisDeferPreloads.flat());
assert.strictEqual(seenMarkers.size, 9);
