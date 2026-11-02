// A module that imports itself calls `check6` through its namespace before the declaration.
import { log } from './log.js';
import * as self6 from './self6.js';

log(self6.check6());
export var mode6 = 'on';
export function set_mode6(value) {
  mode6 = value;
}
export function check6() {
  return mode6 === 'on' ? 'NEVER_on' : 'LIVE_self_early';
}
