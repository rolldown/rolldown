import defer * as t1 from './t1.js';
import defer * as t2 from './t2.js';

globalThis.events = [];
globalThis.readOther = () => t2.value;
export const first = t1.value;
export const loaded = t1.loaded;
export const readSecond = () => t2.value;
