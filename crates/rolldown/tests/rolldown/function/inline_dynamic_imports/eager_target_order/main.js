import { pending } from './first.js';
import './middle.js';
import { value } from './last.js';

export { pending, value };
export const load = () => import('./lazy.js');
