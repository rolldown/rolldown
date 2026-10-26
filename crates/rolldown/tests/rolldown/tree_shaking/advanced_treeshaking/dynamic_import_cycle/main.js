globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
import { enabled } from './flag.js';

export function main() {
  if (enabled()) import('./a.js');
  return 1;
}
