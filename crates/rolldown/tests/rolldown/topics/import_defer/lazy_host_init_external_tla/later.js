import { b } from './b.js';

globalThis.__initLog.push('later');
export function later() {
  return b;
}
