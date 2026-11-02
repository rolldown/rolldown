// `b1.js` runs first and calls `check1` through the namespace object.
import './b1.js';

export var mode1 = 'on';
export function set_mode1(value) {
  mode1 = value;
}
export function check1() {
  return mode1 === 'on' ? 'NEVER_on' : 'LIVE_namespace_early';
}
