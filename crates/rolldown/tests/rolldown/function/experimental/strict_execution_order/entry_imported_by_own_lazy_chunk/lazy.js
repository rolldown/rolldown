import { shared } from './main.js';
globalThis.__events.push('lazy');
export const run = () => shared();
