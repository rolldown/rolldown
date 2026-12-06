import { r1 } from './r1.js';
import { r2 } from './r2.js';
import { p1 } from './p1.js';
import { p2 } from './p2.js';

globalThis.__initLog.push('deferred');
export const value = [r1, r2, p1, p2];
