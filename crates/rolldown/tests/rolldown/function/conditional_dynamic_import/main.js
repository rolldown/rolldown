// The comment keeps both modules out of the bundle.
export const ignored = () => import(/* @vite-ignore */ globalThis.c ? './p.js' : './q.js');
// Both imports keep the source phase.
export const source = () => import.source(globalThis.c ? 'x.wasm' : 'y.wasm');
