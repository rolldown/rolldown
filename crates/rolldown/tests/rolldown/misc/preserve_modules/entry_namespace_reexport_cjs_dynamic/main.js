import * as M from './M.js';
import * as E from './E.js';

export { M, E };
export const getStatic = () => M;
export const getDynamic = () => import('./M.js');
export const getDynamicE = () => import('./E.js');
