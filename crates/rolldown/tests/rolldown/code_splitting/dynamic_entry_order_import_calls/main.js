const { store } = await import('./store.js');
const { create } = await import('./create.js');

export const names = [store.name, create('other').name];
