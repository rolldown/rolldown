import source wasm from 'wasm-pkg/add.wasm';
// The same external in the evaluation phase: a separate binding.
import { add } from 'wasm-pkg/add.wasm';
import { wasm as wasmFromDep } from './reexport.js';
// Unused: it stays, as Rollup keeps `import 'ext'`. It stays in the source phase, so no bare
// `import` evaluates the external.
import source unused from 'wasm-pkg/unused.wasm';

export { wasm, wasmFromDep, add };
export const loadWasm = () => import.source('wasm-pkg/add.wasm');
