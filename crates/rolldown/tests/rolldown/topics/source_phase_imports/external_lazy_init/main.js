import source wasm from 'wasm-pkg/add.wasm';
export { extNs } from './unwrapped_ns.js';
export { loadLazy, loadLazy2 } from './loaders.js';
import { barrelWasm } from './barrel.js';
export { staticWasm, eagerNs, namedValue } from './pure/barrel.js';

export const loadEager = () => [
  require('./eager_static.js'),
  require('./eager_ns.js'),
  require('./eager_named.js'),
];
export const loadConsumer = () => import('./consumer.js');
export { barrelWasm, wasm };
