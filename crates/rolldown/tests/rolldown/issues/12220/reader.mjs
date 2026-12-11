import assert from 'node:assert/strict';
import { read, update } from './main.mjs';
import * as legacy from './legacy.cjs';

assert.deepEqual(read(), { default: 'inner', value: 1 });
update();
assert.equal(legacy.default.value, 2);
