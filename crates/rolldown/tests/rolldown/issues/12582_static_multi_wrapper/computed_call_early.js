import db from './computed_call_via.cjs';
const k = globalThis.__k12582 ?? 'valueOf';
const x = db[k]();
delete x.url;
