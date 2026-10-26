globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
import { enabled } from './flag.js';

if (enabled()) await import('./a.js');

export const done = true;
