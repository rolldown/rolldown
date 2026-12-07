import { useApp } from './public_app.js';
log.push('route');
export const route = () => useApp().plugins.length;
