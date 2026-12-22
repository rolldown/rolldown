import source wasm from './add.wasm';

export { wasm };
export const loadWasm = () => import.source('./add.wasm');
