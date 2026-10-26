import { a, missing } from './mod.cjs';
console.log(JSON.stringify([a, missing ?? null]));
