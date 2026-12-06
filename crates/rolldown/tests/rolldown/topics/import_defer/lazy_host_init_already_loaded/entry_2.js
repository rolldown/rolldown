import { a1, a2, s } from './lib/barrel.js';
import { shared } from './shared.js';

globalThis.__initLog.push('entry_2');
export const result = [a1, a2, s, shared];
