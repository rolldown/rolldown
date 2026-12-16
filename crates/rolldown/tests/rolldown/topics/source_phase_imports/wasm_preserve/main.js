import source first from './add.wasm?first';
import source wasm from './add.wasm';
import { wasm as wasmFromDep } from './reexport.js';
// Unused: tree shaking removes the source module, but the asset is still emitted, as for the
// asset module type.
import source unused from './unused.wasm';

export { first, wasm, wasmFromDep };
export const loadWasm = () => import.source('./add.wasm');
export function loadShadowed(wasm) {
  return [wasm, import.source('./add.wasm')];
}
