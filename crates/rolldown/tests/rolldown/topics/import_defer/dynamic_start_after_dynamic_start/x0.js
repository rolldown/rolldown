// The entry imports this module, so this call can start `d0.js` before `t.js` evaluates.
export const load = () => import('./d0.js');
