import { log } from './log.js';
import defer * as ns from './x.js';
import defer * as nsDelete from './y.js';
import * as eager from './barrel.js';
import { cns } from './barrel.js';
import { beforeLaterClassIsGlobalTypeError } from './before_error.js';
import { TypeError as CustomTypeError } from './later_error.js';

export { beforeLaterClassIsGlobalTypeError };

const errorName = (fn) => {
  try {
    fn();
    return 'none';
  } catch (error) {
    if (error.constructor === globalThis.TypeError) {
      return 'TypeError';
    }
    return `other:${error.constructor.name}`;
  }
};

// Plain assignments preserve RHS side effects and do not evaluate `x`.
export const setError = errorName(() => {
  ns.value = (log.push('rhs'), 2);
});
export const computedSetError = errorName(() => {
  ns['value'] = 3;
});
export const destructureError = errorName(() => {
  [ns.value] = [4];
});
export const objectDestructureError = errorName(() => {
  ({ a: ns.value } = { a: 4 });
});
export const emptyForOfError = errorName(() => {
  for (ns.value of []) {
    log.push('empty-for-of');
  }
});
export const forOfError = errorName(() => {
  for (ns.value of [5]) {
    log.push('for-of-body');
  }
});
export const emptyForInError = errorName(() => {
  for (ns.value in {}) {
    log.push('empty-for-in');
  }
});
export const forInError = errorName(() => {
  for (ns.value in { k: 1 }) {
    log.push('for-in-body');
  }
});
export const eagerSetError = errorName(() => {
  eager.ns.value = 10;
});
export const eagerCjsSetError = errorName(() => {
  eager.cns.foo = 10;
});
export const reexportCjsSetError = errorName(() => {
  cns.foo = 10;
});
export const reflectSetResult = Reflect.set(ns, 'value', 6);
export const reflectDeleteThenResult = Reflect.deleteProperty(nsDelete, 'then');
export const deleteThenResult = delete nsDelete.then;
export const afterSet = [...log];

// Compound assignment and update evaluate `x` before throwing.
export const updateError = errorName(() => {
  ns.value += 1;
});
export const afterUpdate = [...log];
export const incrementError = errorName(() => {
  ns.value++;
});

// Conditional assignments preserve short-circuiting and RHS side effects.
export const andShortCircuit = (ns.zero &&= (log.push('and-short'), 2));
export const andAssignError = errorName(() => {
  ns.value &&= (log.push('and-run'), 2);
});
export const orShortCircuit = (ns.value ||= (log.push('or-short'), 2));
export const orAssignError = errorName(() => {
  ns.zero ||= (log.push('or-run'), 2);
});
export const nullishShortCircuit = (ns.zero ??= (log.push('nullish-short'), 2));
export const nullishAssignError = errorName(() => {
  ns.nil ??= (log.push('nullish-run'), 2);
});

// Deleting an absent property evaluates `y` and returns `true`; deleting an export throws.
export const deleteMissingResult = delete nsDelete.missing;
export const afterDeleteMissing = [...log];
export const negatedDeleteMissingResult = !delete nsDelete.missing;
export const deleteOptionalMissingResult = delete nsDelete?.missing;
export const reflectDeleteMissingResult = Reflect.deleteProperty(nsDelete, 'missing');
export const reflectDeleteValueResult = Reflect.deleteProperty(nsDelete, 'value');
export const deleteError = errorName(() => {
  delete nsDelete.value;
});
export const deleteOptionalError = errorName(() => {
  delete nsDelete?.value;
});
export const eagerDeleteError = errorName(() => {
  delete eager.ns.value;
});
export const reexportCjsUpdateError = errorName(() => {
  cns.foo += 1;
});
export const reexportCjsDeleteMissingResult = delete cns.missing;
export const reexportCjsDeleteError = errorName(() => {
  delete cns.foo;
});
export const eagerCjsDeleteError = errorName(() => {
  delete eager.cns.foo;
});

// Mutations of objects exported through the namespace stay unchanged.
ns.obj.count = 2;
ns.obj.count += 1;
eager.ns.obj.count += 1;
ns.obj.extra = 1;
export const deleteExportedPropResult = delete ns.obj.extra;
export const objCount = ns.obj.count;

// Dynamic-key and aliased writes stay unchanged (not lowered in sloppy output).
const dynamicKey = 'value';
export const dynamicSetError = errorName(() => {
  ns[dynamicKey] = 7;
});
const alias = ns;
export const aliasedSetError = errorName(() => {
  alias.value = 8;
});

export const value = ns.value;
export const yValue = nsDelete.value;
export const cnsFoo = cns.foo;
export const finalLog = [...log];

// Local parameter shadowing `TypeError` must not capture lowered throws.
export const shadowedParamIsGlobalTypeError = ((TypeError) => {
  try {
    ns.value = 9;
    return false;
  } catch (error) {
    return (
      error.constructor === globalThis.TypeError &&
      !(error instanceof TypeError) &&
      !(error instanceof CustomTypeError)
    );
  }
})(class LocalTypeError extends Error {});

export const customTypeErrorIsDistinct = CustomTypeError !== globalThis.TypeError;
