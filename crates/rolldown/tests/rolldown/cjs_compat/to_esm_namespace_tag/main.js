import * as staticNs from './static-ns.cjs';
import * as mapNs from './map-exports.cjs';
import defaultOnly from './default-only.cjs';
import { value as dynSharedValue } from './dyn-shared.cjs';
import { mergedDefault } from './merged-default.js';
import { mergedNs } from './merged-ns.js';
import { carrierNs } from './carrier-barrel.js';
import * as extNs from 'ext-ns';
import extShimDefault from 'ext-shim';
import { extShimNs } from './shim-ext.mjs';
import { getExtMixedNodeDefault } from './node-reader.mjs';
import extMixedPlainDefault from 'ext-mixed';
import { extMixedNs } from './shim-mixed.mjs';
import extDefaultOnly from 'ext-default-only';
import * as starWrapper from './star-wrapper.js';

export * as reexportedNs from './reexport-ns.cjs';
export * as extReexportedNs from 'ext-ns';

export {
  staticNs,
  mapNs,
  defaultOnly,
  dynSharedValue,
  mergedDefault,
  mergedNs,
  carrierNs,
  extNs,
  extShimDefault,
  extShimNs,
  getExtMixedNodeDefault,
  extMixedPlainDefault,
  extMixedNs,
  extDefaultOnly,
  starWrapper,
};

export const loadDynOnly = () => import('./dyn-only.cjs');
export const loadDynShared = () => import('./dyn-shared.cjs');
export const loadExtDyn = () => import('ext-dyn');
export const loadExtDynExpr = (spec) => import(spec);
