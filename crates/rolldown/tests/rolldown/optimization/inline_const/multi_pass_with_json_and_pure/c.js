import { B } from './b.js';
import { unusedHelper } from './pure.js';

export const C = B + '!';
export const unused = unusedHelper(C);
