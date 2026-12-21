// `t1` starts `lib/b1.js`, and `lib/b1.js` starts this module through `lib/b2.js`. `t2` also imports `lib/b1.js`, so `t2` is not ready while this module evaluates.
globalThis.log ??= [];
globalThis.log.push('f reads ' + globalThis.readT2());
export const f = 'F';
