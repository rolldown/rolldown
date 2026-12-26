import { toNamespace, getRouter } from './router.js';
export function getContext() {
  return 'context';
}
async function loadRoutes() {
  const routes = await import('./routes.js');
  return [routes.route(), getRouter()];
}
export const serverExports = toNamespace({ loadRoutes });
