import assert from 'node:assert/strict';
import obj from './dep.cjs';
import * as ns from './ns_escape.cjs';
import * as nsDef from './ns_default_escape.cjs';
import { dep as barrelDep } from './barrel_dep.mjs';
import * as barrelObj from './barrel_ns_escape.mjs';
import * as barrelMember from './barrel_member_escape.mjs';
import { dep as barrelWritable } from './barrel_write.mjs';
import { res as barrelWrittenRes } from './barrel_write_dep.cjs';
import { ns as barrelNsWritable } from './barrel_ns_write.mjs';
import { res as barrelNsWrittenRes } from './barrel_ns_write_dep.cjs';
import cjsBarrelObj from './cjs_barrel.cjs';
import { res as dynRes } from './dyn_dep.cjs';
import localEval from './local_eval.cjs';
import localEscape from './local_escape.cjs';
import localDynWrite from './local_dyn_write.cjs';
import localDelete from './local_delete.cjs';
import localModMethod from './local_mod_method.cjs';
import localDefPropEscape from './local_defprop_escape.cjs';
import staticObj from './static_only.cjs';
import { flag as namedFlag } from './named_only.cjs';
import * as nsStatic from './ns_static.cjs';
import * as staticBarrel from './barrel_static.mjs';
import * as nsComp from './ns_computed_escape.cjs';
import compWrite from './computed_write.cjs';
import compCall from './computed_call.cjs';

function bump(x) {
  x.res += 3;
}
function bumpNs(x) {
  x.default.res += 3;
}
function bumpBarrel(x) {
  x.dep.res += 3;
}
function sink(x) {
  return x;
}

// 1. Exact #12437 reproduction: default import passed to mutating helper.
bump(obj);
assert.equal(obj.res, 3);
assert.equal(obj.res ? 'mutated' : 'stale', 'mutated');

// 2. Namespace import escaped directly or via `.default`.
bumpNs(ns);
assert.equal(ns.res, 3);
assert.equal(ns.res ? 'mutated' : 'stale', 'mutated');

bump(nsDef.default);
assert.equal(nsDef.res, 3);
assert.equal(nsDef.default.res, 3);
assert.equal(nsDef.res ? 'mutated' : 'stale', 'mutated');

// 3. Re-exports through ESM barrels (escaping binding, namespace, member, and direct writes).
bump(barrelDep);
assert.equal(barrelDep.res, 3);
assert.equal(barrelDep.res ? 'mutated' : 'stale', 'mutated');

bumpBarrel(barrelObj);
assert.equal(barrelObj.dep.res, 3);
assert.equal(barrelObj.dep.res ? 'mutated' : 'stale', 'mutated');

bump(barrelMember.dep);
assert.equal(barrelMember.dep.res, 3);
assert.equal(barrelMember.dep.res ? 'mutated' : 'stale', 'mutated');

barrelWritable.res = 3;
assert.equal(barrelWrittenRes, 3);
assert.equal(barrelWrittenRes ? 'mutated' : 'stale', 'mutated');

barrelNsWritable.default.res = 3;
assert.equal(barrelNsWrittenRes, 3);
assert.equal(barrelNsWrittenRes ? 'mutated' : 'stale', 'mutated');

// 4. Forwarding through DirectCjsReexport (`module.exports = require(...)`).
bump(cjsBarrelObj);
assert.equal(cjsBarrelObj.res, 3);
assert.equal(cjsBarrelObj.res ? 'mutated' : 'stale', 'mutated');

// 5. Dynamic import of an ESM barrel that forwards a CJS default export.
const dyn = await import('./dyn_barrel.mjs');
dyn.dep.res = 3;
assert.equal(dynRes, 3);
assert.equal(dynRes ? 'mutated' : 'stale', 'mutated');

// 6. Local direct eval inside the CJS module mutating `exports.res`.
assert.equal(localEval.res, 3);
assert.equal(localEval.res ? 'mutated' : 'stale', 'mutated');

// 7. Local CJS escapes and mutations inside the CJS module itself.
assert.equal(localEscape.res, 3);
assert.equal(localEscape.res ? 'mutated' : 'stale', 'mutated');

assert.equal(localDynWrite.res, 3);
assert.equal(localDynWrite.res ? 'mutated' : 'stale', 'mutated');

assert.equal(localDelete.res, undefined);
assert.equal(localDelete.res === 0 ? 'stale' : 'deleted', 'deleted');

localModMethod.bump();
assert.equal(localModMethod.res, 3);
assert.equal(localModMethod.res ? 'mutated' : 'stale', 'mutated');

assert.equal(localDefPropEscape.res, 3);
assert.equal(localDefPropEscape.res ? 'mutated' : 'stale', 'mutated');

// 8. Computed accesses that escape, write, or call must still bail out inlining.
const defKey = ['default'].pop();
bump(nsComp[defKey]);
assert.equal(nsComp.res, 3);
assert.equal(nsComp.res ? 'mutated' : 'stale', 'mutated');

const resKey = ['res'].pop();
compWrite[resKey] = 3;
assert.equal(compWrite.res, 3);
assert.equal(compWrite.res ? 'mutated' : 'stale', 'mutated');

const bumpKey = ['bump'].pop();
compCall[bumpKey]();
assert.equal(compCall.res, 3);
assert.equal(compCall.res ? 'mutated' : 'stale', 'mutated');

// 9. Controls that must stay inlined (including non-escaping computed reads).
const dynKey = ['foo'].pop();
assert.equal(staticObj[dynKey] ? 'present' : 'absent', 'present');
assert.equal(
  staticObj &&
    typeof staticObj === 'object' &&
    'flag' in staticObj &&
    typeof staticObj[dynKey] === 'number'
    ? staticObj.flag
      ? 'CONTROL_UNFOLDED_STATIC'
      : 'ok'
    : 'bad',
  'ok',
);
assert.equal(sink(namedFlag), false);
assert.equal(namedFlag ? 'CONTROL_UNFOLDED_NAMED' : 'ok', 'ok');
assert.equal(nsStatic[dynKey] && nsStatic.default[dynKey] ? 'present' : 'absent', 'present');
assert.equal(nsStatic.default.flag ? 'CONTROL_UNFOLDED_NS_DEFAULT' : 'ok', 'ok');
assert.equal(staticBarrel.dep[dynKey] ? 'present' : 'absent', 'present');
assert.equal(staticBarrel.dep.flag ? 'CONTROL_UNFOLDED_BARREL' : 'ok', 'ok');
