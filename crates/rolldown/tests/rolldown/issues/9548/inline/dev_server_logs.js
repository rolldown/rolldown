import { useApp } from './public_app.js';
log.push('dev_server_logs');
export default { name: 'dev-server-logs', hook: () => useApp() };
