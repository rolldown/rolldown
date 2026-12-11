import source original from './add.wasm';

export { original };

export async function loadNested() {
  const wasm = await import.source('./add.wasm');
  if (!(wasm instanceof WebAssembly.Module)) throw new Error('expected wasm');
  return wasm;
}
