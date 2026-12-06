import { double } from './pure.js';
import { s1 } from './s1.js';
import { s2 } from './s2.js';

globalThis.__initLog.push('deferred');
export const value = [double(3), s1, s2];
