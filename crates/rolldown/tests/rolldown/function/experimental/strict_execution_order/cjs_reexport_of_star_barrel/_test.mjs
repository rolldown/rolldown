import assert from 'node:assert/strict';
import main from './dist/main.js';

assert.strictEqual(main.value, 'value');
