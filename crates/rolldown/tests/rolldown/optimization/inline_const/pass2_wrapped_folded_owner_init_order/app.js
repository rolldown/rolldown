import './setup.js';
import { A } from './derive.js';

(globalThis.order ??= []).push(`app ${A} ${globalThis.ok}`);
export const result = [A, globalThis.ok];
