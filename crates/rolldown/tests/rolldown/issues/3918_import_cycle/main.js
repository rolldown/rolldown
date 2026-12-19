import { ns } from './sibling.js';

export function load() {
  return import('./empty.js');
}

export const result = ns === (await load());
