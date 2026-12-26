import * as NS from './dep/ns.js';

const wrap = (x) => ({ x });
class Box {
  constructor(x) {
    this.x = x;
  }
}
let flag = Boolean(1);

export const droppedDirect = /* @__PURE__ */ wrap(NS.f);
export const droppedObject = /* @__PURE__ */ wrap({ a: NS.f, fn: () => NS.g() });
export const droppedArray = /* @__PURE__ */ wrap([NS.f, NS.g]);
export const droppedConditional = /* @__PURE__ */ wrap(flag ? NS.f : NS.g);
export const droppedLogical = /* @__PURE__ */ wrap(NS.f || NS.g);
export const droppedNew = /* @__PURE__ */ new Box({ a: NS.f });
export const used = { _tag: 'String' };
