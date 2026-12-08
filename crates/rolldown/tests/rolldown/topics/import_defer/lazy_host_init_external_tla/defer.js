import defer * as a from './a.js';
import defer * as l from './later.js';

export const read = () => [a.a, l.later()];
