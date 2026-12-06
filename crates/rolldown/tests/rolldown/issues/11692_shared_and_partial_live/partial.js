import { partialDep } from './partial-dep.js';

export function partial() {
  return `partial:${partialDep.tag}`;
}
