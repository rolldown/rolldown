import assert from 'node:assert';
import { readdirSync } from 'node:fs';
import { createRequire } from 'node:module';
import { sep } from 'node:path';

const require = createRequire(import.meta.url);
const configName = process.env.SCENARIO_CONFIG ?? globalThis.__configName;
const isCjs = configName === 'cjs' || configName === 'strict-cjs';
const isStrict = configName === 'strict-es' || configName === 'strict-cjs';
// Code outside the bundle loads the entries: `require()` for CJS output, `import()` for ESM output.
const load = async (name) =>
  isCjs ? require(`./dist/${name}.js`) : await import(`./dist/${name}.js`);

const index = await load('index');
const { foreign, required } = index;

if (isStrict) {
  const extOrder = await index.loadExtOrder();
  assert.strictEqual(extOrder.own, 'own');
  assert.ok(globalThis.__extOrder.indexOf('ext') < globalThis.__extOrder.indexOf('seg'));
  assert.strictEqual((await load('seg_pure')).pure, foreign);
  const mixedFacade = await load('seg_mixed_star');
  assert.deepStrictEqual([mixedFacade.mixed_star, mixedFacade.sep], [foreign, sep]);
} else {
  // Keep facades for entries `group` cannot expose (#11767); `seg_local` (and ESM-only external entries) merge.
  const facades = [
    'seg_ambiguous_then.js',
    'seg_barrel.js',
    'seg_barrel_named.js',
    'seg_cjs_only.js',
    'seg_commonjs.js',
    'seg_ext_order.js',
    'seg_external.js',
    'seg_external_named.js',
    ...(isCjs ? ['seg_external_ns.js', 'seg_external_only.js'] : []),
    'seg_mixed_star.js',
    'seg_named.js',
    'seg_namespace.js',
    'seg_pure.js',
    'seg_single_then.js',
    'seg_star.js',
  ];
  const files = readdirSync(new URL('./dist', import.meta.url));
  assert.deepStrictEqual(files.filter((file) => file.startsWith('seg_')).sort(), facades);
  const group = await load('group');
  assert.strictEqual(group.s_local(), 'local');

  assert.strictEqual((await load('seg_pure')).pure, foreign);
  assert.strictEqual((await load('seg_star')).star, foreign);
  assert.strictEqual((await load('seg_barrel')).barrel, foreign);
  assert.strictEqual((await load('seg_barrel_named')).barrel_x, 37);
  assert.strictEqual((await load('seg_cjs_only')).only_x, 37);
  assert.strictEqual((isCjs ? await load('seg_external_only') : group).only_sep, sep);
  assert.strictEqual((isCjs ? await load('seg_external_ns') : group).path_ns.sep, sep);
  const externalFacade = await load('seg_external');
  assert.deepStrictEqual([externalFacade.external, externalFacade.sep], [foreign, sep]);
  const externalNamedFacade = await load('seg_external_named');
  assert.deepStrictEqual(
    [externalNamedFacade.external_named, externalNamedFacade.sep],
    [foreign, sep],
  );
  const mixedStarFacade = await load('seg_mixed_star');
  assert.deepStrictEqual([mixedStarFacade.mixed_star, mixedStarFacade.sep], [foreign, sep]);
  const namespaceFacade = await load('seg_namespace');
  assert.deepStrictEqual([namespaceFacade.namespace, namespaceFacade.lib.x], [foreign, 37]);
  const namedFacade = await load('seg_named');
  assert.deepStrictEqual([namedFacade.named, namedFacade.named_x], [foreign, 37]);
  const commonjsFacade = await load('seg_commonjs');
  assert.strictEqual(commonjsFacade.default.required, required);
  if (!isCjs) {
    assert.strictEqual(commonjsFacade.required, required);
  }

  // Internal `import()` returns each entry's exports; redirected namespaces reject writes.
  const pure = await index.loadPure();
  assert.strictEqual(pure.pure, foreign);
  assert.strictEqual(Reflect.set(pure, 'pure', null), false);
  const star = await index.loadStar();
  assert.deepStrictEqual([star.star, star.x], [foreign, 37]);
  const barrel = await index.loadBarrel();
  assert.deepStrictEqual([barrel.barrel, barrel.x], [foreign, 37]);
  const external = await index.loadExternal();
  assert.deepStrictEqual([external.external, external.sep], [foreign, sep]);
  assert.strictEqual(Reflect.set(external, 'external', null), false);
  const externalNamed = await index.loadExternalNamed();
  assert.deepStrictEqual([externalNamed.external_named, externalNamed.sep], [foreign, sep]);
  const mixedStar = await index.loadMixedStar();
  assert.deepStrictEqual([mixedStar.mixed_star, mixedStar.x, mixedStar.sep], [foreign, 37, sep]);
  assert.strictEqual(Reflect.set(mixedStar, 'mixed_star', null), false);
  const extOrder = await index.loadExtOrder();
  assert.deepStrictEqual([extOrder.own, extOrder.extra], ['own', 37]);
  assert.strictEqual(Reflect.set(extOrder, 'own', null), false);
  assert.ok(globalThis.__extOrder.indexOf('ext') < globalThis.__extOrder.indexOf('seg'));
  if (!isCjs) {
    // Competing external stars omit ambiguous `then`; a single external star calls its `then`.
    globalThis.__thenCalls = [];
    const ambiguous = await index.loadAmbiguousThen();
    assert.deepStrictEqual(Object.keys(ambiguous).sort(), [
      'left_only',
      'own_ambiguous',
      'right_only',
      'x',
    ]);
    assert.deepStrictEqual(
      [ambiguous.own_ambiguous, ambiguous.x, ambiguous.left_only, ambiguous.right_only],
      ['ambiguous', 37, 'left', 'right'],
    );
    assert.deepStrictEqual(globalThis.__thenCalls, []);
    const single = await index.loadSingleThen();
    assert.deepStrictEqual(single, { winner: 'left' });
    assert.deepStrictEqual(globalThis.__thenCalls, ['left']);
  }
  const namespace = await index.loadNamespace();
  assert.deepStrictEqual([namespace.namespace, namespace.lib.x], [foreign, 37]);
  const named = await index.loadNamed();
  assert.deepStrictEqual([named.named, named.named_x], [foreign, 37]);
  assert.strictEqual(Reflect.set(named, 'named', null), false);
  assert.strictEqual((await index.loadCommonjs()).required, required);
}
