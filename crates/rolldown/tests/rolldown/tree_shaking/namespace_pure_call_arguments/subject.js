import * as ns from './dep/index.js';

export const unused = /* @__PURE__ */ ns.f({
  x: ns.x,
  nested: /* @__PURE__ */ ns.f(ns.x),
});
export const foo = 'bar';
