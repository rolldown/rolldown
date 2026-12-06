import { shared } from './shared.js';

export function other() {
  return `other:${shared.tag}`;
}
