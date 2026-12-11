import { early } from './early.js';
import { cyclicResult, cyclicStatic } from './cyclic.js';
import { loadShadowed, wasm } from './late.js';
import source b from './b.wasm';

export { b, cyclicResult, cyclicStatic, early, loadShadowed, wasm };
export const loadB = () => import.source('./b.wasm');
export const loadOther = () => import('./other.js');
