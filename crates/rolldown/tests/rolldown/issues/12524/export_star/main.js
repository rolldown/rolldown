import { getName } from './index.js';

(globalThis.order ??= []).push('main');
export const result = [getName(), globalThis.order];
