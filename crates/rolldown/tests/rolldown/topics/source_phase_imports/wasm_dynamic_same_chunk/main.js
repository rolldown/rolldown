import { early } from './early.js';
import source wasm from './add.wasm';

export { early, wasm };
export const loadWasm = () => import.source('./add.wasm');
export const loadOther = () => import('./other.js');
