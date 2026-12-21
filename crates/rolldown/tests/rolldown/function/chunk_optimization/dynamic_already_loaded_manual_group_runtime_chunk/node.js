import flag from './flag.js';
import { a } from './vendor/a.js';
export { flag, a };
export const loadFlag = () => import('./flag.js');
export const loadLazy = () => import('./lazy.js');
export const loadCjs = () => import('./vendor/b.cjs');
