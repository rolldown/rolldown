import { store } from './store.js';

export const create = (name) => ({ name, root: () => store });
