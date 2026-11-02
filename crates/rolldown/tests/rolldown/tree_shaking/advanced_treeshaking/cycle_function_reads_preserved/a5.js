// `b5.js` runs first and calls `check5` through a function of its own.
import './b5.js';

export var mode5 = 'on';
export function set_mode5(value) {
  mode5 = value;
}
export function check5() {
  return mode5 === 'on' ? 'NEVER_on' : 'LIVE_chain_early';
}
