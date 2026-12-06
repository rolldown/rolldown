import defer * as t1 from './t1.js';

globalThis.log ??= [];
globalThis.log.push('main ' + t1.value);
