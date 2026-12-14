import assert from 'node:assert/strict';
import { jsx as render, jsxs, useState, receiver } from './index.cjs';

assert.equal(render('span'), 'span');
assert.equal(jsxs('div'), 'div');
assert.equal(useState(42)[0], 42);
assert.equal(receiver()(), undefined);
assert.equal(receiver?.()(), undefined);
const bound = receiver?.();
assert.equal(bound(), undefined);
assert.equal(receiver`tag`(), undefined);
