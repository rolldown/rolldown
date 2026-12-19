export const Symbol = 'local';
export const load = () => import('./a.js');
export const shared = () => import('./shared.js');
export const effect = () => import('./effect.js');
