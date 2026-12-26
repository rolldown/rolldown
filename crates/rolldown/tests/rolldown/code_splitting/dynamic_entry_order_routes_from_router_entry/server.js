import { __exportAll, loadRoutes } from './router.js';
export function getStartContext() {
  return 'ctx';
}
export const lazyRouter = () => import('./router.js');
export const server_exports = /* @__PURE__ */ __exportAll({ default: () => loadRoutes });
