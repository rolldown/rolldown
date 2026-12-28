import './barrel.js';
import { shared } from './shared.js';
import { enabled } from './writer.js';

export function read() {
  shared.enable();
  return [shared.value, shared.chained.value, enabled];
}
