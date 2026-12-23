import * as ns from 'ext';
import * as nsDeadMixed from 'ext-dead-mixed';
import { readDefault } from './default.js';
import { readDeadSingleDefault } from './dead-single.js';
import { readDeadMixedDefault } from './dead-mixed-default.js';
import * as liveShim from './live-shim.js';
import liveShimNodeDefault from 'ext-live-shim';
import { readLiveShimDefault } from './live-shim-default.js';
import { readBundledDeadDefault } from './bundled-dead.js';
import * as bundledMixedNs from './bundled-mixed.cjs';
import { readBundledMixedDefault } from './bundled-mixed-default.js';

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
  bundledDead: {
    defaultValue: readBundledDeadDefault(),
  },
  bundledMixed: {
    namespace: Object.prototype.toString.call(bundledMixedNs),
    descriptor: Object.getOwnPropertyDescriptor(bundledMixedNs, Symbol.toStringTag),
    value: bundledMixedNs.value,
    defaultValue: readBundledMixedDefault(),
  },
});
