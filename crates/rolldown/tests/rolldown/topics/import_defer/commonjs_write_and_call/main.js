import log from './log.cjs';
import defer * as ns from './t.cjs';

const key = 'foo';
const missingKey = 'missing';
const throws = (fn) => {
  try {
    fn();
  } catch (e) {
    return e instanceof TypeError;
  }
  return false;
};

// `set` returns false and evaluates nothing (spec: [[Set]] of a module namespace).
export const setThrows = throws(() => (ns.foo = 'bar')) && throws(() => (ns[key] = 'bar'));
export const afterSet = [...log];

// `delete` evaluates the module, and then returns false for an export.
export const deleteThrows =
  throws(() => delete ns.foo) && throws(() => delete ns[key]) && delete ns[missingKey];
export const afterDelete = [...log];

// A write to a property of an export reads the export first.
ns.obj.value = 2;
export const objValue = ns.obj.value;

// Each call form keeps the namespace object as `this`.
const isNamespace = (value) => value !== undefined && value !== globalThis && 'self' in value;
export const calls = [
  isNamespace(ns.self()),
  isNamespace(ns.self?.()),
  isNamespace(ns?.self()),
  isNamespace(ns['self']()),
  isNamespace(ns.tag`x`),
];
