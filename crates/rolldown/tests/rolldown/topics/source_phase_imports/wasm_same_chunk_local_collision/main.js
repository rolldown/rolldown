import source staticWasm from './add.wasm';
import cjsReader from './cjs_reader.cjs';

export { staticWasm };

export async function loadNested() {
  const add_default = await import.source('./add.wasm');
  if (!(add_default instanceof WebAssembly.Module)) throw new Error('expected wasm');
  return add_default;
}

export const loadFromCjs = cjsReader.loadFromCjs;
