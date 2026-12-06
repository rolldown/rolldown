import { s1 } from './s1.js';
import { double } from './pure.js';
import { s2 } from './s2.js';
import { y } from './y.js';

globalThis.__initLog.push('entry_a');
export const result = [s1, double(2), s2, y];
