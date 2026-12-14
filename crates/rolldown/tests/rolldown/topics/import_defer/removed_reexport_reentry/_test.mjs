import assert from 'node:assert/strict';
import './dist/main.js';

assert.deepEqual(globalThis.events, ['c reads TypeError']);
