import * as Base64 from './dep/ns.js';

const instanceOf = (ctor, opts) => ({ ctor, opts });

export const File = /* @__PURE__ */ instanceOf(globalThis.File, {
  toCodecJson: () => Base64.f() + Base64.g(),
});
export const RegExp = /* @__PURE__ */ instanceOf(globalThis.RegExp, {
  from: globalThis.Array.from,
  hasOwn: globalThis.Object.prototype.hasOwnProperty,
});
export const Unknown = /* @__PURE__ */ instanceOf(globalThis.customGetter, {
  tag: 'unknown',
});
export const Used = { _tag: 'String' };
