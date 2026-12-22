import * as star from './star.js';

export { star };
export const loadLazyStar = () => import('./lazy-star.js');
export const loadLazy = () => import('./lazy.cjs');
