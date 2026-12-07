import { log } from './gate.js';
import defer * as t0 from './t0.js';
import defer * as t1 from './t1.js';
import defer * as t2 from './t2.js';
import defer * as t3 from './t3.js';
import defer * as t4 from './t4.js';
import defer * as t5 from './t5.js';

log.push('runner-body');
try {
  log.push('in-runner:t0=' + t0.v);
} catch (e) {
  log.push('in-runner:ERR:' + e.name + ':' + e.message);
}
export const readRest = () => [t1.v, t2.v, t3.v, t4.v, t5.v];
