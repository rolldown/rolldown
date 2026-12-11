import legacy from './legacy.cjs';
import './reader.mjs';

export function read() {
  return legacy;
}

export function update() {
  legacy.value = 2;
}
