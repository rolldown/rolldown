import * as ns from './mod.js';
const alias = ns;
export const a = alias.a;
const { b } = alias;
const { DEAD_unread } = alias;
export { b };
export const inner = alias.c.inner;
function readD(namespace) {
  return namespace.d;
}
export const d = readD(alias);
export const reexported = alias.reexported;
export const same = alias === ns;
export const kind = typeof alias;
