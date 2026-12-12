import './first.js';
import { E } from './barrel.js';
globalThis.log.push('e1');
export const run = (x) => x && E;
