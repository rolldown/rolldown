import en from './en-us.js';
import { shared } from './shared.js';

export const out = [en.about, shared];
export const load = () => import('./en-us.js');
