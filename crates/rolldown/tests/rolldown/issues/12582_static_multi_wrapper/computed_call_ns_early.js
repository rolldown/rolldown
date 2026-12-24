import * as ns from './computed_call_ns_via.cjs';
const k = globalThis.__k12582 ?? 'valueOf';
const x = ns.default[k]();
delete x.url;
