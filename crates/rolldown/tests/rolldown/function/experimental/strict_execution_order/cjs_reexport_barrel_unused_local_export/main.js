import { cjs, snapshot } from './barrel.js';
import { bump } from './state.js';

bump();
export const result = [cjs, snapshot];
export const load = () => import('./lazy-barrel.js').then(({ lazy }) => lazy);
