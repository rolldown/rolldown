// `t1` starts `lib/b.js`, and `lib/b.js` starts this module. `t2` also imports `lib/b.js`, so `t2` is not ready while this module evaluates.
globalThis.log ??= [];
globalThis.log.push('f reads ' + globalThis.readT2());
export const f = 'F';
