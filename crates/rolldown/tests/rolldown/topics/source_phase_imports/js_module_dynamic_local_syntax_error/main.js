export { loadWithParam } from './param.js';
export { loadNextToClass, LocalError } from './class.js';
export { OtherError } from './other.js';
export const load = () => import.source('./dep.js');
