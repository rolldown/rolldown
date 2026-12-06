import { DEP_VALUE } from './lib/with-dep.js';
import { BARREL_VALUE } from './lib/barrel.js';
import { LEAF_VALUE } from './lib/mid-effect.js';
import { WRAPPED_VALUE } from './lib/wrapped-barrel.js';

export const live = () => [
  DEP_VALUE,
  BARREL_VALUE,
  LEAF_VALUE,
  WRAPPED_VALUE,
  require('./lib/wrapped.js').WRAPPED_VALUE,
];
