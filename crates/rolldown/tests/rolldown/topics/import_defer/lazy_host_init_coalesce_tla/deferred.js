import { t1 } from './t1.js';
import { t2 } from './t2.js';

globalThis.__initLog.push('deferred');
export const value = [t1, t2];
