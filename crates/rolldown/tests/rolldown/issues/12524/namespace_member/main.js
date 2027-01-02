import * as ns from './index.js';

(globalThis.order ??= []).push('main');
export const result = [ns.getName, globalThis.order];
