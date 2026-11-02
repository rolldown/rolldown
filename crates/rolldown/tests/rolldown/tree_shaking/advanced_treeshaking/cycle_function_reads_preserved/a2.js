// `b2.js` runs first and calls a closure that a binding holds.
import './b2.js';

export var mode2 = 'on';
export function set_mode2(value) {
  mode2 = value;
}
