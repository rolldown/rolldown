import { a } from './a.js';
globalThis.events.push('d');
setTimeout(() => globalThis.events.push('d reads ' + a()), 0);
