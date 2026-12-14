import assert from 'node:assert';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { runInNewContext } from 'node:vm';

const distUrl = new URL('./dist/main.js', import.meta.url);
const code = readFileSync(distUrl, 'utf8');
const configName = globalThis.__configName ?? 'esm';

const verifyExports = (m, isStrict) => {
  assert.strictEqual(m.setError, 'TypeError');
  assert.strictEqual(m.computedSetError, 'TypeError');
  assert.strictEqual(m.destructureError, 'TypeError');
  assert.strictEqual(m.objectDestructureError, 'TypeError');
  assert.strictEqual(m.emptyForOfError, 'none');
  assert.strictEqual(m.forOfError, 'TypeError');
  assert.strictEqual(m.emptyForInError, 'none');
  assert.strictEqual(m.forInError, 'TypeError');
  assert.strictEqual(m.eagerSetError, 'TypeError');
  assert.strictEqual(m.eagerCjsSetError, 'TypeError');
  assert.strictEqual(m.reexportCjsSetError, 'TypeError');
  assert.strictEqual(m.reflectSetResult, false);
  assert.strictEqual(m.reflectDeleteThenResult, true);
  assert.strictEqual(m.deleteThenResult, true);
  assert.deepStrictEqual([...m.afterSet], ['rhs']);

  assert.strictEqual(m.updateError, 'TypeError');
  assert.deepStrictEqual([...m.afterUpdate], ['rhs', 'x']);
  assert.strictEqual(m.incrementError, 'TypeError');

  assert.strictEqual(m.andShortCircuit, 0);
  assert.strictEqual(m.andAssignError, 'TypeError');
  assert.strictEqual(m.orShortCircuit, 1);
  assert.strictEqual(m.orAssignError, 'TypeError');
  assert.strictEqual(m.nullishShortCircuit, 0);
  assert.strictEqual(m.nullishAssignError, 'TypeError');

  assert.strictEqual(m.deleteMissingResult, true);
  assert.deepStrictEqual(
    [...m.afterDeleteMissing],
    ['rhs', 'x', 'and-run', 'or-run', 'nullish-run', 'y'],
  );
  assert.strictEqual(m.negatedDeleteMissingResult, false);
  assert.strictEqual(m.deleteOptionalMissingResult, true);
  assert.strictEqual(m.reflectDeleteMissingResult, true);
  assert.strictEqual(m.reflectDeleteValueResult, false);
  assert.strictEqual(m.deleteError, 'TypeError');
  assert.strictEqual(m.deleteOptionalError, 'TypeError');
  assert.strictEqual(m.eagerDeleteError, 'TypeError');
  assert.strictEqual(m.reexportCjsUpdateError, 'TypeError');
  assert.strictEqual(m.reexportCjsDeleteMissingResult, true);
  assert.strictEqual(m.reexportCjsDeleteError, 'TypeError');
  assert.strictEqual(m.eagerCjsDeleteError, 'TypeError');

  assert.strictEqual(m.deleteExportedPropResult, true);
  assert.strictEqual(m.objCount, 4);

  const expectedUnlowered = isStrict ? 'TypeError' : 'none';
  assert.strictEqual(m.dynamicSetError, expectedUnlowered);
  assert.strictEqual(m.aliasedSetError, expectedUnlowered);

  assert.strictEqual(m.beforeLaterClassIsGlobalTypeError, true);
  assert.strictEqual(m.shadowedParamIsGlobalTypeError, true);
  assert.strictEqual(m.customTypeErrorIsDistinct, true);

  assert.strictEqual(m.value, 1);
  assert.strictEqual(m.yValue, 10);
  assert.strictEqual(m.cnsFoo, 1);
  assert.deepStrictEqual(
    [...m.finalLog],
    ['rhs', 'x', 'and-run', 'or-run', 'nullish-run', 'y', 'cjs'],
  );
};

if (configName === 'iife') {
  assert.ok(!code.includes('"use strict"'));
  const ctx = {};
  ctx.globalThis = ctx;
  runInNewContext(code, ctx);
  verifyExports(ctx.bundle, false);
} else if (configName === 'umd') {
  assert.ok(!code.includes('"use strict"'));

  // Global sloppy script branch
  const globalCtx = {};
  globalCtx.globalThis = globalCtx;
  runInNewContext(code, globalCtx);
  verifyExports(globalCtx.bundle, false);

  // CommonJS branch
  const cjsExports = {};
  const cjsCtx = { exports: cjsExports, module: { exports: cjsExports } };
  cjsCtx.globalThis = cjsCtx;
  runInNewContext(code, cjsCtx);
  verifyExports(cjsCtx.module.exports, false);
} else if (
  configName === 'cjs' ||
  configName === 'cjs-strict-order' ||
  configName === 'cjs-minify'
) {
  assert.ok(!code.includes('"use strict"'));
  const require = createRequire(import.meta.url);
  verifyExports(require('./dist/main.js'), false);
} else if (configName === 'cjs-strict') {
  assert.ok(code.includes('"use strict"'));
  assert.ok(!code.includes('Cannot modify a module namespace object'));
  const require = createRequire(import.meta.url);
  verifyExports(require('./dist/main.js'), true);
} else {
  assert.ok(!code.includes('Cannot modify a module namespace object'));
  const m = await import('./dist/main.js');
  verifyExports(m, true);
}
