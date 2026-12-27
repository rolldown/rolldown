import assert from 'node:assert';
import { result } from './dist/main.js';

assert.deepStrictEqual(result, ['app', ['before', 'setup2', 'setup1', 'after', 'main']]);
