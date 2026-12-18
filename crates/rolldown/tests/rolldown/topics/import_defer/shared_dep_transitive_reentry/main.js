import defer * as a from './a.js';
import defer * as b from './b.js';

globalThis.events = [];
globalThis.readOther = () => b.value;
export const first = a.value;
export const second = b.value;
