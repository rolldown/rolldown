import { about } from './en-us.js';
import { shared } from './shared.js';

export const out = [about, shared];
export const load = () => import('./en-us.js');
