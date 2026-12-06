import { m1 } from './m1.js';
import { m2 } from './m2.js';
import { m3 } from './m3.js';

globalThis.__initLog.push('deferred');
export const value = [m1, m2, m3];
