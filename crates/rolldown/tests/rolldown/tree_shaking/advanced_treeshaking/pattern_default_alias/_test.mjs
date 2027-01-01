import assert from 'node:assert';

import { results } from './dist/main.js';
assert.deepStrictEqual(results, ['written', 'written', 'written', 'written']);
