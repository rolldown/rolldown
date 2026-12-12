import { lib } from './big.js';
import { simple } from './simple.js';
import { lib2 } from './big2.js';
import { lib3 } from './big3.js';
globalThis.events.push('editor ' + lib() + ' ' + simple() + ' ' + lib2() + ' ' + lib3());
