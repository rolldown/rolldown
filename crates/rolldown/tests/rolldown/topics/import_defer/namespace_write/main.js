import { log } from './log.js';
import defer * as ns from './x.js';
import defer * as nsDelete from './y.js';
import * as eager from './barrel.js';
import { cns } from './barrel.js';
import { beforeError } from './before_error.js';
import { TypeError as CustomTypeError, Proxy as CustomProxy } from './later_error.js';

const dyn = [];
const dynamicKey = 'value';
const k = (s) => s;
const alias = ns;
const err = (fn) => {
  try {
    fn();
    return 'none';
  } catch (e) {
    return e.constructor === globalThis.TypeError ? 'TypeError' : `other:${e.message || e.name}`;
  }
};
const coerceKey = (trace, failAt, tag) => {
  let n = 0;
  return {
    [Symbol.toPrimitive]() {
      trace.push(tag ? `c${++n}:${tag()}` : `c${++n}`);
      if (n === failAt) throw new Error(`fail-${n}`);
      return 'missing';
    },
  };
};
const setNs = (p, rhs) => err(() => (ns[p] = rhs()));
const destructNs = (p) => err(() => ([ns[p]] = [4]));
const objDestructNs = (p, src, onDef) => err(() => ({ value: ns[p] = (onDef?.(), 0) } = src));
const forOfNs = (getP, xs) =>
  err(() => {
    for (ns[getP()] of xs) dyn.push('for-of');
  });
const andNs = (p, t) => (ns[p] &&= (dyn.push(t), 2));
const orNs = (p, rhs) => (ns[p] ||= rhs());
const nullishNs = (p, t) => (ns[p] ??= (dyn.push(t), 2));
const andY = (p, t) => (nsDelete[p] &&= (dyn.push(t), 2));
const delY = (p) => delete nsDelete[p];
const delYOpt = (p) => delete nsDelete?.[p];
const delCns = (p) => delete cns[p];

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
  dynamicPlain: [
    setNs(dynamicKey, () => (dyn.push('rhs'), 7)),
    setNs(Symbol.toStringTag, () => 'x'),
    err(() => ([ns[(dyn.push('arr-key'), dynamicKey)]] = [4])),
    ...['_', '__proto__', Symbol.toStringTag].map(destructNs),
    objDestructNs({ toString: () => (dyn.push('to-key'), 'value') }, { value: 4 }),
    forOfNs(() => (dyn.push('empty-key'), dynamicKey), []),
    forOfNs(() => (dyn.push('key'), dynamicKey), [5]),
    err(() => {
      for (ns[dynamicKey] in { k: 1 }) dyn.push('for-in');
    }),
    err(() => (eager.ns[dynamicKey] = 10)),
    err(() => ([eager.ns[dynamicKey]] = [10])),
    err(() => (eager.cns[k('foo')] = 10)),
    err(() => (cns[k('foo')] = 10)),
    delY('then'),
    err(() => delY(Symbol.toStringTag)),
    delY(Symbol.iterator),
  ],
  dynamicDestructureOrder: (() => {
    const obj = [],
      iter = [];
    obj.push(
      objDestructNs(
        coerceKey(obj, 1),
        {
          get value() {
            obj.push('get');
          },
        },
        () => obj.push('def'),
      ),
    );
    iter.push(
      err(() => {
        [ns[coerceKey(iter, 1)] = (iter.push('def'), 0)] = {
          [Symbol.iterator]: () => (
            iter.push('iter'),
            {
              next: () => (iter.push('next'), { value: undefined, done: false }),
              return: () => (iter.push('close'), {}),
            }
          ),
        };
      }),
    );
    return { obj, iter };
  })(),
  afterSet: [...log],
  // Compound assignment and update evaluate `x` before throwing.
  update: err(() => (ns.value += 1)),
  afterUpdate: [...log],
  increment: err(() => ns.value++),
  dynamicUpdates: [
    err(() => (ns[dynamicKey] += 1)),
    err(() => ns[dynamicKey]++),
    err(() => ([ns[ns.value]] = [1])),
  ],
  // Logical assignments preserve short-circuiting, key coercion, and RHS side effects.
  andShort: (ns.zero &&= (log.push('and-short'), 2)),
  andAssign: err(() => (ns.value &&= (log.push('and-run'), 2))),
  orShort: (ns.value ||= (log.push('or-short'), 2)),
  orAssign: err(() => (ns.zero ||= (log.push('or-run'), 2))),
  nullishShort: (ns.zero ??= (log.push('nullish-short'), 2)),
  nullishAssign: err(() => (ns.nil ??= (log.push('nullish-run'), 2))),
  dynamicLogical: [
    andNs('zero', 'and-short'),
    err(() => andNs('value', 'and')),
    orNs('value', () => (dyn.push('or-short'), 2)),
    err(() => orNs('zero', () => (dyn.push('or'), 2))),
    nullishNs('zero', 'nullish-short'),
    err(() => nullishNs('nil', 'nullish')),
    (nsDelete[Symbol.toStringTag] ||= (dyn.push('sym-short'), 2)),
    err(() => andY(Symbol.toStringTag, 'sym')),
    err(() => (eager.ns[k('zero')] ||= (dyn.push('eager'), 2))),
    (eager.ns['value'] ||= (dyn.push('lit-short'), 2)),
    err(() => (eager['ns']['zero'] ||= (dyn.push('bracket'), 2))),
    err(() => (eager.ns['a-b'] ||= (dyn.push('non-ident'), 2))),
  ],
  dynamicLogicalOrder: (() => {
    const esm = [],
      proto = [];
    esm.push(err(() => orNs(coerceKey(esm, 2), () => (esm.push('rhs'), 1))));
    Object.prototype.get = () => (proto.push('get'), 1);
    try {
      proto.push(err(() => proto.push(String(andY('then', 'proto-rhs')))));
    } finally {
      delete Object.prototype.get;
    }
    return { esm, proto };
  })(),
  // Absent-key deletion evaluates `y` and returns `true`; existing exports throw.
  yBeforeDelete: log.includes('y'),
  deleteMissing: delete nsDelete.missing,
  afterDeleteMissing: [...log],
  negatedDeleteMissing: !delete nsDelete.missing,
  deleteOptionalMissing: delete nsDelete?.missing,
  reflectDeleteMissing: Reflect.deleteProperty(nsDelete, 'missing'),
  reflectDeleteValue: Reflect.deleteProperty(nsDelete, 'value'),
  deleteExport: err(() => delete nsDelete.value),
  deleteOptional: err(() => delete nsDelete?.value),
  eagerDelete: err(() => delete eager.ns.value),
  dynamicDeletes: [
    delY('missing'),
    delYOpt('missing'),
    err(() => delY('value')),
    err(() => delYOpt('value')),
    err(() => delete eager.ns[dynamicKey]),
    err(() => delete eager.ns?.[dynamicKey]),
  ],
  dynamicCjs: (() => {
    const trace = [];
    const hasCjs = () => log.includes('cjs');
    trace.push(
      err(() => (cns[coerceKey(trace, 2, hasCjs)] ||= (trace.push(`rhs:${hasCjs()}`), 1))),
    );
    return [
      trace,
      err(() => (cns[k('foo')] += 1)),
      delCns('missing'),
      err(() => delCns('foo')),
      err(() => delete eager.cns[k('foo')]),
    ];
  })(),
  reexportCjsUpdate: err(() => (cns.foo += 1)),
  reexportCjsDeleteMissing: delete cns.missing,
  reexportCjsDelete: err(() => delete cns.foo),
  eagerCjsDelete: err(() => delete eager.cns.foo),
  // Exported object mutations and namespace-as-key writes stay unchanged.
  deleteExportedProp:
    ((ns.obj.count = 2),
    (ns.obj.count += 1),
    (eager.ns.obj.count += 1),
    (ns[k('obj')].count += 1),
    (ns.obj[k('count')] += 1),
    (eager.ns.obj[k('count')] += 1),
    (ns.obj.extra = 1),
    delete ns.obj.extra &&
      ((ns[k('obj')].extra = 1), delete ns[k('obj')].extra) &&
      ((ns.obj[k('extra')] = 1), delete ns.obj[k('extra')]) &&
      ((eager.ns.obj[k('extra')] = 1), delete eager.ns.obj[k('extra')])),
  objCount: ns.obj.count,
  namespaceAsKey: (() => {
    const o = {};
    o[ns] = 1;
    o[eager.ns] = 2;
    return o.x === 2 && delete o[ns] && !('x' in o);
  })(),
  // Aliased writes stay unlowered in sloppy output.
  aliasedSet: [err(() => (alias.value = 8)), err(() => (alias[dynamicKey] = 8))],
  value: ns.value,
  yValue: nsDelete.value,
  cnsFoo: cns.foo,
  finalLog: [...log],
  dynLog: dyn,
  // Local `TypeError` and `Proxy` parameters must not capture lowered writes.
  shadowedParam: ((TypeError, Proxy) =>
    Proxy !== globalThis.Proxy &&
    [() => (ns.value = 9), () => ([ns[dynamicKey]] = [9]), () => (ns[k('zero')] ||= 9)].every(
      (fn) => {
        try {
          fn();
          return false;
        } catch (e) {
          return (
            e.constructor === globalThis.TypeError &&
            !(e instanceof TypeError) &&
            !(e instanceof CustomTypeError)
          );
        }
      },
    ))(class LocalTypeError extends Error {}, class LocalProxy {}),
  customGlobals: CustomTypeError !== globalThis.TypeError && CustomProxy !== globalThis.Proxy,
};
