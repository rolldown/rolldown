import { p1 } from './p1.js';
import defer * as p2ns from './p2.js';
import { y } from './y.js';

globalThis.__initLog.push('entry_sub_2');
export const result = [p1, y];
export const readP2 = () => p2ns.p2;
