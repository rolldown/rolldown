import './editor.js';
export const version = 1;
globalThis.loadA = () => import('./a.js');
globalThis.loadB = () => import('./b.js');
