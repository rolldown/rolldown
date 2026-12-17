import * as ns from './reexp.mjs';

globalThis.result = [ns.foo, ns.cjsVal, globalThis.shadowedRan || false];

export const load = () => import('./lib/shadowed.mjs');
