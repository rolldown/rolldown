// The own module calls `check4` before the declaration.
import { log } from './log.js';
import './b4.js';

log(check4());
export var mode4 = 'on';
export function set_mode4(value) {
  mode4 = value;
}
function check4() {
  return mode4 === 'on' ? 'NEVER_on' : 'LIVE_own_early';
}
