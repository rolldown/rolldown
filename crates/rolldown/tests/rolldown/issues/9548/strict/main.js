import './pause.js';
import { message } from './b.js';
log.push('main ' + message);
globalThis.loadB = import('./b.js').then((m) => log.push('dyn ' + m.message));
