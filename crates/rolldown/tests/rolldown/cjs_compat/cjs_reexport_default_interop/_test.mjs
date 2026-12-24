import assert from 'node:assert/strict';
import {
  babelLibNsX,
  babelLibX,
  condLibNsX,
  condLibX,
  cycleX,
  libNsX,
  libX,
  multiLibNsX,
  multiLibX,
} from './dist/main.js';

assert.equal(libX, 42);
assert.equal(libNsX, 42);
assert.equal(multiLibX, 42);
assert.equal(multiLibNsX, 42);
assert.equal(babelLibX, 42);
assert.equal(babelLibNsX, 42);
assert.equal(condLibX, 42);
assert.equal(condLibNsX, 42);
assert.equal(cycleX, undefined);
