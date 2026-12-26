import { VALUE } from './constants.js';
import './first.js';
import './second.js';

export const read = () => VALUE;
export const lazyB = () => import('./b.js').then((m) => m.read(1));
export const lazyC = () => import('./c.js').then((m) => m.read());
