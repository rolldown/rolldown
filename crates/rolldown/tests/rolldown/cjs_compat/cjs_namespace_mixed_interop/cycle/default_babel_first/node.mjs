import d from './legacy.cjs';
import './mid.js';

export function getD() {
  return d;
}

console.log('node', JSON.stringify(d));
