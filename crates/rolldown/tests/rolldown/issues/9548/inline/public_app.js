import { createApp } from './internal_app.js';
log.push('public_app');
export const app = createApp();
export function useApp() {
  return app;
}
