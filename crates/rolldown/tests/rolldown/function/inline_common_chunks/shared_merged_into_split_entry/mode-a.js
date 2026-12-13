import { simple } from './simple.js';
import { lib } from './big.js';
globalThis.events.push('mode-a ' + simple() + ' ' + lib());
