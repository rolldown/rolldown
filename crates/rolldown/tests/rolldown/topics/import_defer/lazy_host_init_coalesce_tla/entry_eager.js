import { t1 } from './t1.js';
import { t2 } from './t2.js';
import { y } from './y.js';

globalThis.__initLog.push('entry_eager');
export const result = [t1, t2, y];
