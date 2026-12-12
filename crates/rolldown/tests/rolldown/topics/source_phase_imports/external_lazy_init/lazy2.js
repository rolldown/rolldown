import source wasm from 'wasm-pkg/add.wasm';
import * as extNs from 'ext-pkg';
globalThis.__runs.push('lazy2');
export { wasm, extNs };
