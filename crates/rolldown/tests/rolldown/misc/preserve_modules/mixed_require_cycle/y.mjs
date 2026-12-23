import x from './x.cjs';
export const name = x.name + 'y';
globalThis.loadedY = name;
