import defer * as t1 from './t1.js';
import defer * as t2 from './t2.js';

globalThis.log ??= [];
globalThis.log.push('main ' + t1.value);
export const readT2 = () => t2.value;
