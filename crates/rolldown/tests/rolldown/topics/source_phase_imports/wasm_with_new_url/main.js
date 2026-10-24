// The same file as a source and as an asset URL: two modules, `add.wasm?rolldown-source` and
// `add.wasm`. They emit the same bytes, so the output has one asset.
import source wasm from './add.wasm';

export { wasm };
export const url = new URL('./add.wasm', import.meta.url).href;
