import source wasm from './add.wasm';
import { wasm as wasmFromDep } from './reexport.js';
// Unused: tree shaking removes the source module, but the asset is still emitted, as for the
// asset module type.
import source unused from './unused.wasm';

export { wasm, wasmFromDep };
export const loadWasm = () => import.source('./add.wasm');
