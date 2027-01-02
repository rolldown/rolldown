import db from './clean_via.cjs';
const k = globalThis.__k12582 ?? 'always';
export const readClean = () => db[k];
