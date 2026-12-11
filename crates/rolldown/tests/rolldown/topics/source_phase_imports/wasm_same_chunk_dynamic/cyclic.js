import './cyclic_early.js';
import source wasm from './add.wasm';

export { cyclicResult } from './cyclic_early.js';
export const cyclicStatic = wasm;
export function loadFromCycle() {
  return import.source('./add.wasm');
}
