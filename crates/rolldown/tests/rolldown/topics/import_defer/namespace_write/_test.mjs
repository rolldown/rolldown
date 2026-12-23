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
  const T = 'TypeError';
  assert.deepStrictEqual(JSON.parse(JSON.stringify(m.results)), {
    beforeError: [T, T],
    set: 'TypeError',
    computedSet: 'TypeError',
    destructure: 'TypeError',
    objectDestructure: 'TypeError',
    emptyForOf: 'none',
    forOf: 'TypeError',
    emptyForIn: 'none',
    forIn: 'TypeError',
    eagerSet: 'TypeError',
    eagerCjsSet: 'TypeError',
    reexportCjsSet: 'TypeError',
    reflectSet: false,
    reflectDeleteThen: true,
    deleteThen: true,
    dynamicPlain: [T, T, T, T, T, T, T, 'none', T, T, T, T, T, T, true, T, true],
    dynamicDestructureOrder: {
      obj: ['get', 'def', 'c1', 'other:fail-1'],
      iter: ['iter', 'next', 'def', 'c1', 'close', 'other:fail-1'],
    },
    afterSet: ['rhs'],
    update: 'TypeError',
    afterUpdate: ['rhs', 'x'],
    increment: 'TypeError',
    dynamicUpdates: [T, T, T],
    andShort: 0,
    andAssign: 'TypeError',
    orShort: 1,
    orAssign: 'TypeError',
    nullishShort: 0,
    nullishAssign: 'TypeError',
    dynamicLogical: [0, T, 1, T, 0, T, 'Deferred Module', T, T, 1, T, T],
    dynamicLogicalOrder: { esm: ['c1', 'rhs', 'c2', 'other:fail-2'], proto: ['undefined', 'none'] },
    yBeforeDelete: false,
    deleteMissing: true,
    afterDeleteMissing: ['rhs', 'x', 'and-run', 'or-run', 'nullish-run', 'y'],
    negatedDeleteMissing: false,
    deleteOptionalMissing: true,
    reflectDeleteMissing: true,
    reflectDeleteValue: false,
    deleteExport: 'TypeError',
    deleteOptional: 'TypeError',
    eagerDelete: 'TypeError',
    dynamicDeletes: [true, true, T, T, T, T],
    dynamicCjs: [['c1:false', 'rhs:true', 'c2:true', 'other:fail-2'], T, true, T, T],
    reexportCjsUpdate: 'TypeError',
    reexportCjsDeleteMissing: true,
    reexportCjsDelete: 'TypeError',
    eagerCjsDelete: 'TypeError',
    deleteExportedProp: true,
    objCount: 7,
    namespaceAsKey: true,
    aliasedSet: [sloppyGap, sloppyGap],
    value: 1,
    yValue: 10,
    cnsFoo: 1,
    finalLog: ['rhs', 'x', 'and-run', 'or-run', 'nullish-run', 'y', 'cjs'],
    dynLog: [
      'rhs',
      'arr-key',
      'to-key',
      'key',
      'and',
      'or',
      'nullish',
      'sym',
      'eager',
      'bracket',
      'non-ident',
    ],
    shadowedParam: true,
    customGlobals: true,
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
