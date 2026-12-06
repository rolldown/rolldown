import { double } from './pure.js';
import { y } from './y.js';

globalThis.__initLog.push('entry_pure');
export const result = [double(5), y];
