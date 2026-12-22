import { sep } from 'node:path';
import { toNamespace, getRouter } from './router.js';
export function getContext() {
  return 'context' + (sep ? '' : '?');
}
async function loadRoutes() {
  const routes = await import('./routes.js');
  return [routes.route(), getRouter()];
}
export const serverExports = toNamespace({ loadRoutes });
