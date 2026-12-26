import { suffix } from 'ext-pkg';
import { getRouter } from './router.js';
export const route = () => `route(${getRouter()})${suffix}`;
