import { log } from './log.js';
await Promise.resolve();
log.push(typeof module === 'object' ? 'a as cjs' : 'a');
