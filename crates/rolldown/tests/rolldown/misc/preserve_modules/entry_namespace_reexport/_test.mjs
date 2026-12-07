import assert from 'node:assert/strict';

import * as counterModule from './dist/counter.js';
import { counter } from './dist/main.js';

assert.deepEqual(Object.keys(counterModule).sort(), ['count', 'increment', 'make']);
assert.equal(counter, counterModule);

counterModule.increment();
assert.equal(counter.count, 1);
assert.deepEqual(counter.make(42), { value: 42 });
