import { DEP_VALUE } from './lib/with-dep.js';
import { BARREL_VALUE } from './lib/barrel.js';
import { WRAPPED_VALUE } from './lib/wrapped-barrel.js';
import { loadWrapped } from './lazy.js';

export const live = () => [DEP_VALUE, BARREL_VALUE, WRAPPED_VALUE, loadWrapped().WRAPPED_VALUE];
