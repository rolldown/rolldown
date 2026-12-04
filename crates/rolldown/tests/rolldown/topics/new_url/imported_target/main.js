export { x } from './x.js';
export const xUrl = new URL('./x.js', import.meta.url);

export const yUrl = new URL('./y.js', import.meta.url);
export const loadY = () => import('./y.js');
