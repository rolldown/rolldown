import { b } from './b.js';
import { a } from './a.js';
import { later } from './later.js';

globalThis.__initLog.push('eager');
export const result = [b, a, later()];
