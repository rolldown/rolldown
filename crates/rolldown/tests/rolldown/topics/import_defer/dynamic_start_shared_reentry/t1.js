// The call runs `leaf.js` after the evaluation of `t1`. `t2` is not evaluated then.
export const loaded = import('./leaf.js');
export const value = 't1';
