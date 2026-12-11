import { app } from './public_app.js';
log.push('entry ' + JSON.stringify(app.plugins));
const r = await import('./route.js');
log.push('route ' + r.route());
