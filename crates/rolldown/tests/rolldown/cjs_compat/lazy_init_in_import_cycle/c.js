import './d.js';
import './lib1.cjs';
import './lib2.cjs';
import './e.js';
import './w1.js';
import './w2.js';

export function g() {
  return require('./w1.js').value;
}

export function k() {
  return require('./w2.js');
}
