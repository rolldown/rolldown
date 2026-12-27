export const load = () => import(/* webpackChunkName: "lazy" */ './lazy.js');
export const loadExternal = () => import(/* webpackIgnore: true */ 'pkg');
export const loadTemplate = () => import(/* webpackIgnore: true */ `pkg`);
export const loadSource = () => import.source(/* webpackIgnore: true */ 'pkg');
export const loadRequired = () => require(/* webpackIgnore: true */ 'pkg');
export const asset = new URL(/* webpackIgnore: true */ `./lazy.js?raw#part`, import.meta.url);
