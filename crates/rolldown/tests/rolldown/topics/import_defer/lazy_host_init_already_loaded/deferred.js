import { a1 } from './a1.js';
import { a2 } from './a2.js';
import { b } from './b.js';
import { c } from './c.js';
import { s } from './s.js';

globalThis.__initLog.push('deferred');
export const value = [a1, b, a2, c, s];
