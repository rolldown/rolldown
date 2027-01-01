import * as dep from './dep.js';
import { DEAD_ImportedArray } from './alias.js';

const wrap = (value, options) => ({ value, options });

// A read of a key of the global object runs no code, also when the key is not a builtin. The
// unused exports keep the declarations through the DCE of the scan stage.
export const DEAD_regexp = /*#__PURE__*/ wrap(globalThis.RegExp, { key: dep.DEAD_regexp_value });
export const DEAD_url = /*#__PURE__*/ wrap(globalThis.URL, { key: dep.DEAD_url_value });
export const DEAD_missing = /*#__PURE__*/ wrap(globalThis.DEAD_missing_global, {
  key: dep.DEAD_missing_value,
});

// A read of a property of a builtin object: a global reference, a property of the global object,
// or a binding of one of these.
export const DEAD_from = Array.from;
export const DEAD_pi = globalThis.globalThis.Math.PI;
const DEAD_NativeArray = globalThis.Array;
export const DEAD_is_array = DEAD_NativeArray.isArray;
export const DEAD_imported_from = DEAD_ImportedArray.from;
const DEAD_global = globalThis;
export const DEAD_global_key = DEAD_global.DEAD_key;

const { assign: DEAD_assign } = Object;
const { hasOwnProperty: DEAD_hasOwn } = Object.prototype;
const { from: DEAD_from_alias } = DEAD_ImportedArray;

export const done = true;
