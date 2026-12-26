export const lazy = () => import('./w.js');
const { serverExports } = await import('./server.js');
export const routes = await serverExports.loadRoutes();
