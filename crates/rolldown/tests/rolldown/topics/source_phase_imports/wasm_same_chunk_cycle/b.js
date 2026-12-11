import { p } from './a.js';
import source wasm from './add.wasm';

export function getWasm() {
  return import.source('./add.wasm');
}

export { p, wasm };
