// `t` dominates this module, but the failed preparation leaves `t` unevaluated, so the call is a
// start that a read of `t` can see.
globalThis.loadD = () => import('./d.js');
