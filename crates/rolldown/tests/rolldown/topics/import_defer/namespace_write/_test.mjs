import assert from 'node:assert';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { runInNewContext } from 'node:vm';

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
const configName = globalThis.__configName ?? 'esm';

const verify = (m, isStrict) => {
  // Known gap in sloppy non-ESM output: aliased writes are not lowered,
  // whereas native `import defer` throws `TypeError`.
  const sloppyGap = isStrict ? 'TypeError' : 'none';
  assert.deepStrictEqual(JSON.parse(JSON.stringify(m.results)), {
    beforeError: 'TypeError',
    beforeProxyError: 'TypeError',
    set: 'TypeError',
    computedSet: 'TypeError',
    dynamicSet: 'TypeError',
    dynamicSymbolSet: 'TypeError',
    destructure: 'TypeError',
    dynamicDestructure: 'TypeError',
    objectDestructure: 'TypeError',
    dynamicObjectDestructure: 'TypeError',
    dynamicDestructureUnderscore: 'TypeError',
    dynamicDestructureProto: 'TypeError',
    dynamicDestructureSymbol: 'TypeError',
    dynamicObjectDestructureOrder: ['get', 'default', 'coerce', 'key failed'],
    dynamicIteratorDestructureOrder: ['iter', 'next', 'default', 'coerce', 'close', 'key failed'],
    emptyForOf: 'none',
    dynamicEmptyForOf: 'none',
    forOf: 'TypeError',
    dynamicForOf: 'TypeError',
    emptyForIn: 'none',
    forIn: 'TypeError',
    dynamicForIn: 'TypeError',
    eagerSet: 'TypeError',
    dynamicEagerSet: 'TypeError',
    dynamicEagerDestructure: 'TypeError',
    eagerCjsSet: 'TypeError',
    dynamicEagerCjsSet: 'TypeError',
    reexportCjsSet: 'TypeError',
    dynamicReexportCjsSet: 'TypeError',
    reflectSet: false,
    reflectDeleteThen: true,
    deleteThen: true,
    dynamicDeleteThen: true,
    dynamicDeleteSymbolTag: 'TypeError',
    dynamicDeleteOtherSymbol: true,
    afterSet: ['rhs', 'dyn-rhs', 'dyn-key', 'to-key'],
    update: 'TypeError',
    afterUpdate: ['rhs', 'dyn-rhs', 'dyn-key', 'to-key', 'x'],
    increment: 'TypeError',
    dynamicUpdate: 'TypeError',
    dynamicIncrement: 'TypeError',
    dynamicNestedKeyDestructure: 'TypeError',
    andShort: 0,
    andAssign: 'TypeError',
    orShort: 1,
    orAssign: 'TypeError',
    nullishShort: 0,
    nullishAssign: 'TypeError',
    dynamicAndShort: 0,
    dynamicAndAssign: 'TypeError',
    dynamicOrShort: 1,
    dynamicOrAssign: 'TypeError',
    dynamicNullishShort: 0,
    dynamicNullishAssign: 'TypeError',
    dynamicLogicalSymbolShort: 'Deferred Module',
    dynamicLogicalSymbolAssign: 'TypeError',
    dynamicLogicalSecondCoerce: ['coerce-1', 'rhs', 'coerce-2', 'second coercion failed'],
    dynamicEagerLogicalAssign: 'TypeError',
    eagerLiteralOrShort: 1,
    eagerBracketOrShort: 1,
    eagerLiteralOrAssign: 'TypeError',
    eagerNonIdentLiteralOrAssign: 'TypeError',
    dynamicInheritedProtoGet: ['undefined'],
    deleteMissing: true,
    afterDeleteMissing: [
      'rhs',
      'dyn-rhs',
      'dyn-key',
      'to-key',
      'x',
      'and-run',
      'or-run',
      'nullish-run',
      'dyn-and-run',
      'dyn-or-run',
      'dyn-nullish-run',
      'sym-and-run',
      'eager-or-run',
      'eager-lit-or-run',
      'eager-non-ident-or-run',
      'y',
    ],
    negatedDeleteMissing: false,
    deleteOptionalMissing: true,
    dynamicDeleteMissing: true,
    dynamicDeleteOptionalMissing: true,
    reflectDeleteMissing: true,
    reflectDeleteValue: false,
    deleteExport: 'TypeError',
    deleteOptional: 'TypeError',
    dynamicDeleteExport: 'TypeError',
    dynamicDeleteOptional: 'TypeError',
    eagerDelete: 'TypeError',
    dynamicEagerDelete: 'TypeError',
    dynamicEagerOptionalDelete: 'TypeError',
    dynamicReexportCjsLogicalSecondCoerce: 'second coercion failed',
    reexportCjsUpdate: 'TypeError',
    dynamicReexportCjsUpdate: 'TypeError',
    reexportCjsDeleteMissing: true,
    dynamicReexportCjsDeleteMissing: true,
    reexportCjsDelete: 'TypeError',
    dynamicReexportCjsDelete: 'TypeError',
    eagerCjsDelete: 'TypeError',
    dynamicEagerCjsDelete: 'TypeError',
    deleteExportedProp: true,
    objCount: 7,
    namespaceAsKey: true,
    aliasedSet: sloppyGap,
    aliasedDynamicSet: sloppyGap,
    value: 1,
    yValue: 10,
    cnsFoo: 1,
    finalLog: [
      'rhs',
      'dyn-rhs',
      'dyn-key',
      'to-key',
      'x',
      'and-run',
      'or-run',
      'nullish-run',
      'dyn-and-run',
      'dyn-or-run',
      'dyn-nullish-run',
      'sym-and-run',
      'eager-or-run',
      'eager-lit-or-run',
      'eager-non-ident-or-run',
      'y',
      'cjs-coerce-1',
      'cjs',
      'cjs-or-rhs',
      'cjs-coerce-2',
    ],
    shadowedParam: true,
    customTypeError: true,
    customProxy: true,
  });
};

const runVm = (ctx = {}) => ((ctx.globalThis = ctx), runInNewContext(code, ctx), ctx);

if (configName === 'iife') {
  assert.ok(!code.includes('"use strict"'));
  verify(runVm().bundle, false);
} else if (configName === 'umd') {
  assert.ok(!code.includes('"use strict"'));
  verify(runVm().bundle, false);
  const cjsExports = {};
  verify(runVm({ exports: cjsExports, module: { exports: cjsExports } }).module.exports, false);
} else if (configName === 'cjs-strict') {
  assert.ok(code.includes('"use strict"'));
  assert.ok(!code.includes('Cannot modify a module namespace object'));
  verify(createRequire(import.meta.url)('./dist/main.js'), true);
} else if (configName.startsWith('cjs')) {
  assert.ok(!code.includes('"use strict"'));
  verify(createRequire(import.meta.url)('./dist/main.js'), false);
} else {
  assert.ok(!code.includes('Cannot modify a module namespace object'));
  verify(await import('./dist/main.js'), true);
}
