import { a, b } from './dep.cjs';
export { a, b, a as z };
export const load = () => import('./lazy.js');
