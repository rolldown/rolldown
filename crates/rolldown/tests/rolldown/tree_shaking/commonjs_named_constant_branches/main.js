import assert from 'node:assert/strict';
import { DEBUG } from './flags.cjs';
import lib, { DEBUG as enabled } from './mutable.cjs';

if (DEBUG) throw new Error('unreachable');
assert.equal(globalThis.flagsLoaded, true);

lib.hook = function () {
  this.DEBUG = true;
};
lib.hook();
if (!enabled) throw new Error('stale flag');
