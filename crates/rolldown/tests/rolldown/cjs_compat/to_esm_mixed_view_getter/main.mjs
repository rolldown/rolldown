import * as ns from 'ext';
import { readDefault } from './default.js';

export const observe = () => ({
  namespace: Object.prototype.toString.call(ns),
  descriptor: Object.getOwnPropertyDescriptor(ns, Symbol.toStringTag),
  value: ns.value,
  defaultValue: readDefault(),
});
