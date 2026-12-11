import { selfPromise } from './state.js';

export const loadA = () => import.source('./a.wasm');
export const loadBSource = () => import.source('./b.wasm');
export const loadBEval = () => import('./b.wasm?phase=source');
export const loadC = () => import.source('./c.wasm');
export const loadD = () => import.source('./d.wasm');

export async function loadExternalCollision() {
  const node_fs_default = await import.source('./e.wasm');
  const default$1 = await import.source('./f.wasm');
  if (typeof node_fs_default !== 'function' || typeof default$1.readFileSync !== 'function') {
    throw new Error('unexpected external binding');
  }
  return { ext: node_fs_default, hasReadFileSync: true };
}

export async function loadCatchSelf() {
  const e = await import.source('./g.wasm');
  if (e !== undefined) throw new Error('expected undefined');
  return { outer: e, self: await selfPromise };
}
