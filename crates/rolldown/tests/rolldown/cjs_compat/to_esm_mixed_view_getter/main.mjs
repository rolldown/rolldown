import * as ns from 'ext';
import * as nsDeadMixed from 'ext-dead-mixed';
import { readDefault } from './default.js';
import { readDeadSingleDefault } from './dead-single.js';
import { readDeadMixedDefault } from './dead-mixed-default.js';
import * as liveShim from './live-shim.js';
import liveShimNodeDefault from 'ext-live-shim';
import { readLiveShimDefault } from './live-shim-default.js';

const liveShimNs = liveShim.ext;

export const observe = () => ({
  direct: {
    namespace: Object.prototype.toString.call(ns),
    descriptor: Object.getOwnPropertyDescriptor(ns, Symbol.toStringTag),
    value: ns.value,
    defaultValue: readDefault(),
  },
  deadSingle: {
    defaultValue: readDeadSingleDefault(),
  },
  deadMixed: {
    namespace: Object.prototype.toString.call(nsDeadMixed),
    descriptor: Object.getOwnPropertyDescriptor(nsDeadMixed, Symbol.toStringTag),
    value: nsDeadMixed.value,
    defaultValue: readDeadMixedDefault(),
  },
  liveShim: {
    namespace: Object.prototype.toString.call(liveShimNs),
    descriptor: Object.getOwnPropertyDescriptor(liveShimNs, Symbol.toStringTag),
    value: liveShimNodeDefault.value,
    defaultValue: readLiveShimDefault(),
    shimRan: globalThis.__liveShimRan,
  },
});
