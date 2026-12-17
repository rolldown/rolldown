export * from './dep.js';
import { foo as internal } from './m.js';
import assert from 'node:assert/strict';

assert.equal(internal(), 'm');
export const load = () => import('./e.js');
