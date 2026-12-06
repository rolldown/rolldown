import { a1, b, a2, c } from './lib/barrel.js';
import { shared } from './shared.js';

globalThis.__initLog.push('entry_1');
export const result = [a1, b, a2, c, shared];
