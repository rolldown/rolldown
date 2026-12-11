import { x } from './legacy.cjs';
import './mid.js';

export function getX() {
  return x;
}

console.log('node', x);
