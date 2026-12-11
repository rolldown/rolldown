import source wasm from './add.wasm';

export { wasm };
export const loadInShared = () => import.source('./add.wasm');
