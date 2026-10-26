import * as ns from './mod.cjs';
console.log(JSON.stringify([ns.a, ns.missing ?? null]));
