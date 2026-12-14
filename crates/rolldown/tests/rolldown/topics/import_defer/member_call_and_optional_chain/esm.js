import log from './log.cjs';

log.push('esm');

export const obj = {
  method(arg) {
    return [this === obj, arg];
  },
  'kebab-method'(arg) {
    return [this === obj, arg];
  },
  nested: {
    inner() {
      return this === obj.nested;
    },
    tag(s, v) {
      return [this === obj.nested, s[0], v];
    },
  },
  Ctor: class {
    constructor(v) {
      this.v = v;
    }
  },
};
export const maybe = Math.random() < 0 ? {} : null;
export const nil = null;
export const undef = undefined;
export const str = 'hi';
export const num = 42;
export function directRead() {
  return typeof this?.init_esm;
}
export function directTag(s, v) {
  return [typeof this?.init_esm, s[0], v];
}
