import assert from 'node:assert/strict';
import { direct, renamed } from './dist/main.js';

assert.deepEqual(Object.getOwnPropertyDescriptor(direct, '__proto__')?.value, { pv: 1 });
assert.deepEqual(Object.getOwnPropertyDescriptor(renamed, '__proto__')?.value, { pv: 2 });
