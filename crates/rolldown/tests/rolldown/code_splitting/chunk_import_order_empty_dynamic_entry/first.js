import { value } from './read.js';
import { name } from './page.js';

export { name, value };
export const load = () => import('./read.js');
