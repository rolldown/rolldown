// `t.js` dominates this module until the call of `x0.js` is a starter. Then this call is a
// starter too.
export const load = () => import('./d1.js');
