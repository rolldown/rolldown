import { kind } from './types.js';

export const protocol = kind;
export const load = () => import('./streams.js');
