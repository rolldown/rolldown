import assert from 'node:assert/strict';
import source, { DEBUG as sourceDebug } from './source.cjs';
import outer, { DEBUG as outerDebug } from './outer.cjs';
import method, { DEBUG as methodDebug } from './method.cjs';
import * as cleared from './cleared.cjs';
import deleted, { DEBUG as deletedDebug } from './deleted.cjs';

method.DEBUG = true;
assert.equal(methodDebug, true);
cleared.default.install(function () {
  this.DEBUG = true;
});
cleared.default.hook();
assert.equal(cleared.DEBUG, true);
deleted.DEBUG = true;
assert.equal(deletedDebug, true);
source.DEBUG = true;
assert.equal(sourceDebug, true);
outer.DEBUG = false;
assert.equal(outerDebug, false);
