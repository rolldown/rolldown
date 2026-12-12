import source wasm from 'wasm-pkg/add.wasm';
import * as extNs from 'ext-pkg';
export { loadLazy, loadLazy2 } from './loaders.js';
import { barrelWasm } from './barrel.js';
export { staticWasm } from './eager_static.js';

export const loadEager = () => require('./eager_static.js');
export const loadConsumer = () => import('./consumer.js');
export { barrelWasm, extNs, wasm };
