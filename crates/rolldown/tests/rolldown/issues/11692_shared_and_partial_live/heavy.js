import { exclusive } from './exclusive.js';
import { shared } from './shared.js';

export function heavy() {
  return `${exclusive.tag}:${shared.tag}`;
}
