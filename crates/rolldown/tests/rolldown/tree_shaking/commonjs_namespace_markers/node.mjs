import { nonNode } from './barrel.js';
export { default as lib } from './node.cjs';
export * as ns from './namespace.cjs';

export function readValue() {
  return nonNode.default.value;
}
