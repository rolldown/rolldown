import assert from 'node:assert';

import { results } from './dist/main.js';
assert.deepStrictEqual(results, ['direct', 'indirect', 'enabled']);
