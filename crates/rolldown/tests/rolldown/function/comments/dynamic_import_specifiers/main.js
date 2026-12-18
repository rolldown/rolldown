export const load = () => import(/* webpackChunkName: "lazy" */ './lazy.js');
export const loadExternal = () => import(/* webpackIgnore: true */ 'pkg');
export const loadTemplate = () => import(/* webpackIgnore: true */ `pkg`);
