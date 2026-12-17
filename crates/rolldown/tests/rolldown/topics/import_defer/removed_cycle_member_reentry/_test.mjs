import assert from 'node:assert/strict';
import './dist/main.js';

assert.deepEqual(globalThis.events, ['s L reads TypeError']);
