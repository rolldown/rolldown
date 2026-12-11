import { early } from './early.js';
import source wasm from './add.wasm';
import source b from './b.wasm';

export { b, early, wasm };
export function loadShadowed(add_default) {
  return [add_default, import.source('./add.wasm')];
}
export const loadB = () => import.source('./b.wasm');
export const loadOther = () => import('./other.js');
