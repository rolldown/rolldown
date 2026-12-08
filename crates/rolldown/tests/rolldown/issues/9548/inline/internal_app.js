import { plugins } from './virtual_plugins.js';
log.push('internal_app');
export function createApp() {
  return { plugins: plugins.map((p) => p.name) };
}
