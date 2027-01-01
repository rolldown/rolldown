import assert from 'node:assert';

import { results } from './dist/main.js';
assert.deepStrictEqual(results, [1, 2, 3]);
