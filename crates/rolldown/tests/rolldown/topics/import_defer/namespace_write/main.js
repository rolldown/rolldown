import { log } from './log.js';
import defer * as ns from './x.js';
import defer * as nsDelete from './y.js';
import * as eager from './barrel.js';
import { cns } from './barrel.js';
import { beforeError } from './before_error.js';
import { TypeError as CustomTypeError } from './later_error.js';

const err = (fn) => {
  try {
    fn();
    return 'none';
  } catch (e) {
    return e.constructor === globalThis.TypeError ? 'TypeError' : `other:${e.constructor.name}`;
  }
};

const dynamicKey = 'value';
const alias = ns;

export const results = {
  beforeError,
  // Plain writes preserve RHS side effects and keep `x`/`y`/`cjs` deferred.
  set: err(() => (ns.value = (log.push('rhs'), 2))),
  computedSet: err(() => (ns['value'] = 3)),
  destructure: err(() => ([ns.value] = [4])),
  objectDestructure: err(() => ({ a: ns.value } = { a: 4 })),
  emptyForOf: err(() => {
    for (ns.value of []) log.push('empty-for-of');
  }),
  forOf: err(() => {
    for (ns.value of [5]) log.push('for-of-body');
  }),
  emptyForIn: err(() => {
    for (ns.value in {}) log.push('empty-for-in');
  }),
  forIn: err(() => {
    for (ns.value in { k: 1 }) log.push('for-in-body');
  }),
  eagerSet: err(() => (eager.ns.value = 10)),
  eagerCjsSet: err(() => (eager.cns.foo = 10)),
  reexportCjsSet: err(() => (cns.foo = 10)),
  reflectSet: Reflect.set(ns, 'value', 6),
  reflectDeleteThen: Reflect.deleteProperty(nsDelete, 'then'),
  deleteThen: delete nsDelete.then,
  afterSet: [...log],
  // Compound assignment and update evaluate `x` before throwing.
  update: err(() => (ns.value += 1)),
  afterUpdate: [...log],
  increment: err(() => ns.value++),
  // Logical assignments preserve short-circuiting and RHS side effects.
  andShort: (ns.zero &&= (log.push('and-short'), 2)),
  andAssign: err(() => (ns.value &&= (log.push('and-run'), 2))),
  orShort: (ns.value ||= (log.push('or-short'), 2)),
  orAssign: err(() => (ns.zero ||= (log.push('or-run'), 2))),
  nullishShort: (ns.zero ??= (log.push('nullish-short'), 2)),
  nullishAssign: err(() => (ns.nil ??= (log.push('nullish-run'), 2))),
  // Absent-key deletion evaluates `y` and returns `true`; existing exports throw.
  deleteMissing: delete nsDelete.missing,
  afterDeleteMissing: [...log],
  negatedDeleteMissing: !delete nsDelete.missing,
  deleteOptionalMissing: delete nsDelete?.missing,
  reflectDeleteMissing: Reflect.deleteProperty(nsDelete, 'missing'),
  reflectDeleteValue: Reflect.deleteProperty(nsDelete, 'value'),
  deleteExport: err(() => delete nsDelete.value),
  deleteOptional: err(() => delete nsDelete?.value),
  eagerDelete: err(() => delete eager.ns.value),
  reexportCjsUpdate: err(() => (cns.foo += 1)),
  reexportCjsDeleteMissing: delete cns.missing,
  reexportCjsDelete: err(() => delete cns.foo),
  eagerCjsDelete: err(() => delete eager.cns.foo),
  // Exported object mutations stay unchanged.
  deleteExportedProp:
    ((ns.obj.count = 2),
    (ns.obj.count += 1),
    (eager.ns.obj.count += 1),
    (ns.obj.extra = 1),
    delete ns.obj.extra),
  objCount: ns.obj.count,
  // Dynamic-key and aliased writes stay unlowered in sloppy output.
  dynamicSet: err(() => (ns[dynamicKey] = 7)),
  aliasedSet: err(() => (alias.value = 8)),
  value: ns.value,
  yValue: nsDelete.value,
  cnsFoo: cns.foo,
  finalLog: [...log],
  // Local `TypeError` parameter must not capture lowered throws.
  shadowedParam: ((TypeError) => {
    try {
      ns.value = 9;
    } catch (e) {
      return (
        e.constructor === globalThis.TypeError &&
        !(e instanceof TypeError) &&
        !(e instanceof CustomTypeError)
      );
    }
    return false;
  })(class LocalTypeError extends Error {}),
  customTypeError: CustomTypeError !== globalThis.TypeError,
};
