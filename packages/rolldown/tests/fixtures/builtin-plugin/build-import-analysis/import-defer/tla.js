import { log } from './log.js';
log.push('tla:before');
await Promise.resolve();
log.push('tla:after');
export const ready = true;
