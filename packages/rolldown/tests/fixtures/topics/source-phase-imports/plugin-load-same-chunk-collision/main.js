import source extStatic from './ext.wasm';
import { selfPromise } from './state.js';

export async function loadReexport() {
  const source = await import.source('./unit.wasm');
  if (!(source instanceof WebAssembly.Module)) throw new Error('expected wasm');
  return source;
}

export async function loadExternal() {
  const node_fs_default = await import.source('./ext.wasm');
  const node_fs = await import.source('./ext.wasm');
  const default$1 = await import.source('./ext-ns.wasm');
  if (typeof default$1.readFileSync !== 'function') throw new Error('expected fs ns');
  return {
    ext: node_fs_default,
    extAgain: node_fs,
    matchesStatic: node_fs_default === extStatic && node_fs === extStatic,
  };
}

export async function loadCatchSelf() {
  const e = await import.source('./catch.wasm');
  if (e !== undefined) throw new Error('expected undefined');
  return { e, selfResult: await selfPromise };
}
