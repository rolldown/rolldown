import assert from 'node:assert/strict';
import { loadB } from 'lib-b/load-b.js';
import { useB } from './shared.js';

const namespace = await loadB();
assert.equal(namespace.default, useB());
assert.equal(namespace.get(), 1);
