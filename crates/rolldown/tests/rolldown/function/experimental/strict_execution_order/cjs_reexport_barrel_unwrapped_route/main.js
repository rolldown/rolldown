import './user.js';
import './other.js';

export const load = () => import('./barrel.js').then(({ a }) => a);
