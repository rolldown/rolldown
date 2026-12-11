import './setup.js';
import defer * as t1 from './t1.js';
import { log } from './log.js';

log.push('main ' + t1.value);
export { log };
