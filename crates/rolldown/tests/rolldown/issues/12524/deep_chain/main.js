import './before.js';
import { getName } from './index.js';
import './after.js';

(globalThis.order ??= []).push('main');
export const result = [getName(), globalThis.order];
