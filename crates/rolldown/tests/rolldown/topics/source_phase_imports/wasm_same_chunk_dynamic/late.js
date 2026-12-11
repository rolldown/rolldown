import source wasm from './add.wasm';

export { wasm };
export function loadShadowed(add_default) {
  return [add_default, import.source('./add.wasm')];
}
