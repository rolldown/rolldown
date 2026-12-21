import assert from 'node:assert/strict';
import * as barrel from './barrel.js';
import { key } from './key.js';
import lib, * as ns from './lib.cjs';

ns.default.a = 2;
assert.equal(lib.a, 2);

barrel.lib.a = 3;
assert.equal(lib.a, 3);

lib[key + '2'] = 4;
assert.equal(lib.b2, 4);

delete lib.a;
assert.deepEqual(Object.keys(lib), ['b', 'default', 'b2']);
