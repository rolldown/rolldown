import { log } from './log.js';
import defer * as ns from './x.js';
import defer * as nsDelete from './y.js';
import * as eager from './barrel.js';
import { cns } from './barrel.js';
import { beforeError, beforeProxyError } from './before_error.js';
import { TypeError as CustomTypeError, Proxy as CustomProxy } from './later_error.js';

const err = (fn) => {
  try {
    fn();
    return 'none';
  } catch (e) {
    return e.constructor === globalThis.TypeError ? 'TypeError' : `other:${e.constructor.name}`;
  }
};

const dynamicKey = 'value';
const zeroKey = 'zero';
const nilKey = 'nil';
const objKey = 'obj';
const countKey = 'count';
const extraKey = 'extra';
const missingKey = 'missing';
const thenKey = 'then';
const fooKey = 'foo';
const underscoreKey = '_';
const protoKey = '__proto__';
const toKeyObj = {
  toString() {
    log.push('to-key');
    return 'value';
  },
};
const alias = ns;

export const results = {
  beforeError,
  beforeProxyError,
  // Plain writes preserve RHS side effects and keep `x`/`y`/`cjs` deferred.
  set: err(() => (ns.value = (log.push('rhs'), 2))),
  computedSet: err(() => (ns['value'] = 3)),
  dynamicSet: err(() => (ns[dynamicKey] = (log.push('dyn-rhs'), 7))),
  dynamicSymbolSet: err(() => (ns[Symbol.toStringTag] = 'x')),
  destructure: err(() => ([ns.value] = [4])),
  dynamicDestructure: err(() => ([ns[(log.push('dyn-key'), dynamicKey)]] = [4])),
  objectDestructure: err(() => ({ a: ns.value } = { a: 4 })),
  dynamicObjectDestructure: err(() => ({ a: ns[toKeyObj] } = { a: 4 })),
  dynamicDestructureUnderscore: err(() => ([ns[underscoreKey]] = [4])),
  dynamicDestructureProto: err(() => ([ns[protoKey]] = [4])),
  dynamicDestructureSymbol: err(() => ([ns[Symbol.toStringTag]] = ['x'])),
  dynamicObjectDestructureOrder: (() => {
    const trace = [];
    const key = {
      [Symbol.toPrimitive]() {
        trace.push('coerce');
        throw new Error('key failed');
      },
    };
    const source = {
      get value() {
        trace.push('get');
      },
    };
    try {
      ({ value: ns[key] = (trace.push('default'), 0) } = source);
    } catch (e) {
      trace.push(e.message);
    }
    return trace;
  })(),
  dynamicIteratorDestructureOrder: (() => {
    const trace = [];
    const key = {
      [Symbol.toPrimitive]() {
        trace.push('coerce');
        throw new Error('key failed');
      },
    };
    const source = {
      [Symbol.iterator]() {
        trace.push('iter');
        return {
          next() {
            trace.push('next');
            return { value: undefined, done: false };
          },
          return() {
            trace.push('close');
            return {};
          },
        };
      },
    };
    try {
      [ns[key] = (trace.push('default'), 0)] = source;
    } catch (e) {
      trace.push(e.message);
    }
    return trace;
  })(),
  emptyForOf: err(() => {
    for (ns.value of []) log.push('empty-for-of');
  }),
  dynamicEmptyForOf: err(() => {
    for (ns[(log.push('dyn-empty-key'), dynamicKey)] of []) log.push('dyn-empty-for-of');
  }),
  forOf: err(() => {
    for (ns.value of [5]) log.push('for-of-body');
  }),
  dynamicForOf: err(() => {
    for (ns[dynamicKey] of [5]) log.push('dyn-for-of-body');
  }),
  emptyForIn: err(() => {
    for (ns.value in {}) log.push('empty-for-in');
  }),
  forIn: err(() => {
    for (ns.value in { k: 1 }) log.push('for-in-body');
  }),
  dynamicForIn: err(() => {
    for (ns[dynamicKey] in { k: 1 }) log.push('dyn-for-in-body');
  }),
  eagerSet: err(() => (eager.ns.value = 10)),
  dynamicEagerSet: err(() => (eager.ns[dynamicKey] = 10)),
  dynamicEagerDestructure: err(() => ([eager.ns[dynamicKey]] = [10])),
  eagerCjsSet: err(() => (eager.cns.foo = 10)),
  dynamicEagerCjsSet: err(() => (eager.cns[fooKey] = 10)),
  reexportCjsSet: err(() => (cns.foo = 10)),
  dynamicReexportCjsSet: err(() => (cns[fooKey] = 10)),
  reflectSet: Reflect.set(ns, 'value', 6),
  reflectDeleteThen: Reflect.deleteProperty(nsDelete, 'then'),
  deleteThen: delete nsDelete.then,
  dynamicDeleteThen: delete nsDelete[thenKey],
  dynamicDeleteSymbolTag: err(() => delete nsDelete[Symbol.toStringTag]),
  dynamicDeleteOtherSymbol: delete nsDelete[Symbol.iterator],
  afterSet: [...log],
  // Compound assignment and update evaluate `x` before throwing.
  update: err(() => (ns.value += 1)),
  afterUpdate: [...log],
  increment: err(() => ns.value++),
  dynamicUpdate: err(() => (ns[dynamicKey] += 1)),
  dynamicIncrement: err(() => ns[dynamicKey]++),
  dynamicNestedKeyDestructure: err(() => ([ns[ns.value]] = [1])),
  // Logical assignments preserve short-circuiting and RHS side effects.
  andShort: (ns.zero &&= (log.push('and-short'), 2)),
  andAssign: err(() => (ns.value &&= (log.push('and-run'), 2))),
  orShort: (ns.value ||= (log.push('or-short'), 2)),
  orAssign: err(() => (ns.zero ||= (log.push('or-run'), 2))),
  nullishShort: (ns.zero ??= (log.push('nullish-short'), 2)),
  nullishAssign: err(() => (ns.nil ??= (log.push('nullish-run'), 2))),
  dynamicAndShort: (ns[zeroKey] &&= (log.push('dyn-and-short'), 2)),
  dynamicAndAssign: err(() => (ns[dynamicKey] &&= (log.push('dyn-and-run'), 2))),
  dynamicOrShort: (ns[dynamicKey] ||= (log.push('dyn-or-short'), 2)),
  dynamicOrAssign: err(() => (ns[zeroKey] ||= (log.push('dyn-or-run'), 2))),
  dynamicNullishShort: (ns[zeroKey] ??= (log.push('dyn-nullish-short'), 2)),
  dynamicNullishAssign: err(() => (ns[nilKey] ??= (log.push('dyn-nullish-run'), 2))),
  dynamicLogicalSymbolShort: (nsDelete[Symbol.toStringTag] ||= (log.push('sym-or-short'), 2)),
  dynamicLogicalSymbolAssign: err(
    () => (nsDelete[Symbol.toStringTag] &&= (log.push('sym-and-run'), 2)),
  ),
  dynamicLogicalSecondCoerce: (() => {
    const trace = [];
    let count = 0;
    const key = {
      [Symbol.toPrimitive]() {
        trace.push(`coerce-${++count}`);
        if (count === 2) throw new Error('second coercion failed');
        return 'missing';
      },
    };
    try {
      ns[key] ||= (trace.push('rhs'), 1);
    } catch (e) {
      trace.push(e.message);
    }
    return trace;
  })(),
  dynamicEagerLogicalAssign: err(() => (eager.ns[zeroKey] ||= (log.push('eager-or-run'), 2))),
  eagerLiteralOrShort: (eager.ns['value'] ||= (log.push('eager-lit-or-short'), 2)),
  eagerBracketOrShort: (eager['ns']['value'] ||= (log.push('eager-bracket-or-short'), 2)),
  eagerLiteralOrAssign: err(() => (eager.ns['zero'] ||= (log.push('eager-lit-or-run'), 2))),
  eagerNonIdentLiteralOrAssign: err(
    () => (eager.ns['a-b'] ||= (log.push('eager-non-ident-or-run'), 2)),
  ),
  dynamicInheritedProtoGet: (() => {
    const trace = [];
    Object.prototype.get = () => {
      trace.push('inherited-get');
      return 1;
    };
    try {
      const result = (nsDelete[thenKey] &&= (trace.push('rhs'), 1));
      trace.push(String(result));
    } catch (e) {
      trace.push(e.name);
    } finally {
      delete Object.prototype.get;
    }
    return trace;
  })(),
  // Absent-key deletion evaluates `y` and returns `true`; existing exports throw.
  deleteMissing: delete nsDelete.missing,
  afterDeleteMissing: [...log],
  negatedDeleteMissing: !delete nsDelete.missing,
  deleteOptionalMissing: delete nsDelete?.missing,
  dynamicDeleteMissing: delete nsDelete[missingKey],
  dynamicDeleteOptionalMissing: delete nsDelete?.[missingKey],
  reflectDeleteMissing: Reflect.deleteProperty(nsDelete, 'missing'),
  reflectDeleteValue: Reflect.deleteProperty(nsDelete, 'value'),
  deleteExport: err(() => delete nsDelete.value),
  deleteOptional: err(() => delete nsDelete?.value),
  dynamicDeleteExport: err(() => delete nsDelete[dynamicKey]),
  dynamicDeleteOptional: err(() => delete nsDelete?.[dynamicKey]),
  eagerDelete: err(() => delete eager.ns.value),
  dynamicEagerDelete: err(() => delete eager.ns[dynamicKey]),
  dynamicEagerOptionalDelete: err(() => delete eager.ns?.[dynamicKey]),
  dynamicReexportCjsLogicalSecondCoerce: (() => {
    let count = 0;
    const key = {
      [Symbol.toPrimitive]() {
        log.push(`cjs-coerce-${++count}`);
        if (count === 2) throw new Error('second coercion failed');
        return 'missing';
      },
    };
    try {
      cns[key] ||= (log.push('cjs-or-rhs'), 1);
      return 'none';
    } catch (e) {
      return e.message;
    }
  })(),
  reexportCjsUpdate: err(() => (cns.foo += 1)),
  dynamicReexportCjsUpdate: err(() => (cns[fooKey] += 1)),
  reexportCjsDeleteMissing: delete cns.missing,
  dynamicReexportCjsDeleteMissing: delete cns[missingKey],
  reexportCjsDelete: err(() => delete cns.foo),
  dynamicReexportCjsDelete: err(() => delete cns[fooKey]),
  eagerCjsDelete: err(() => delete eager.cns.foo),
  dynamicEagerCjsDelete: err(() => delete eager.cns[fooKey]),
  // Exported object mutations and namespace-as-key writes stay unchanged.
  deleteExportedProp:
    ((ns.obj.count = 2),
    (ns.obj.count += 1),
    (eager.ns.obj.count += 1),
    (ns[objKey].count += 1),
    (ns.obj[countKey] += 1),
    (eager.ns.obj[countKey] += 1),
    (ns.obj.extra = 1),
    delete ns.obj.extra &&
      ((ns[objKey].extra = 1), delete ns[objKey].extra) &&
      ((ns.obj[extraKey] = 1), delete ns.obj[extraKey]) &&
      ((eager.ns.obj[extraKey] = 1), delete eager.ns.obj[extraKey])),
  objCount: ns.obj.count,
  namespaceAsKey: (() => {
    const o = {};
    o[ns] = 1;
    o[eager.ns] = 2;
    const v = o.x;
    return v === 2 && delete o[ns] && !('x' in o);
  })(),
  // Aliased writes stay unlowered in sloppy output.
  aliasedSet: err(() => (alias.value = 8)),
  aliasedDynamicSet: err(() => (alias[dynamicKey] = 8)),
  value: ns.value,
  yValue: nsDelete.value,
  cnsFoo: cns.foo,
  finalLog: [...log],
  // Local `TypeError` and `Proxy` parameters must not capture lowered writes.
  shadowedParam: ((TypeError, Proxy) => {
    const check = (fn) => {
      try {
        fn();
      } catch (e) {
        return (
          e.constructor === globalThis.TypeError &&
          !(e instanceof TypeError) &&
          !(e instanceof CustomTypeError)
        );
      }
      return false;
    };
    return (
      check(() => (ns.value = 9)) &&
      check(() => ([ns[dynamicKey]] = [9])) &&
      check(() => (ns[zeroKey] ||= 9)) &&
      Proxy !== globalThis.Proxy
    );
  })(class LocalTypeError extends Error {}, class LocalProxy {}),
  customTypeError: CustomTypeError !== globalThis.TypeError,
  customProxy: CustomProxy !== globalThis.Proxy,
};
