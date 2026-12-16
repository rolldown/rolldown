import assert from 'node:assert';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { runInNewContext } from 'node:vm';

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
const configName = globalThis.__configName ?? 'esm';

const verify = (m, isStrict) => {
  // Known gap in sloppy non-ESM output: dynamic-key and aliased writes are not lowered,
  // whereas native `import defer` throws `TypeError`.
  const sloppyGap = isStrict ? 'TypeError' : 'none';
  assert.deepStrictEqual(JSON.parse(JSON.stringify(m.results)), {
    beforeError: 'TypeError',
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
    afterSet: ['rhs'],
    update: 'TypeError',
    afterUpdate: ['rhs', 'x'],
    increment: 'TypeError',
    andShort: 0,
    andAssign: 'TypeError',
    orShort: 1,
    orAssign: 'TypeError',
    nullishShort: 0,
    nullishAssign: 'TypeError',
    deleteMissing: true,
    afterDeleteMissing: ['rhs', 'x', 'and-run', 'or-run', 'nullish-run', 'y'],
    negatedDeleteMissing: false,
    deleteOptionalMissing: true,
    reflectDeleteMissing: true,
    reflectDeleteValue: false,
    deleteExport: 'TypeError',
    deleteOptional: 'TypeError',
    eagerDelete: 'TypeError',
    reexportCjsUpdate: 'TypeError',
    reexportCjsDeleteMissing: true,
    reexportCjsDelete: 'TypeError',
    eagerCjsDelete: 'TypeError',
    deleteExportedProp: true,
    objCount: 4,
    dynamicSet: sloppyGap,
    aliasedSet: sloppyGap,
    value: 1,
    yValue: 10,
    cnsFoo: 1,
    finalLog: ['rhs', 'x', 'and-run', 'or-run', 'nullish-run', 'y', 'cjs'],
    shadowedParam: true,
    customTypeError: true,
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
