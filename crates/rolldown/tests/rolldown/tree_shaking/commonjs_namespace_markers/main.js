import assert from 'node:assert/strict';
import babel, { value } from './babel.cjs';
import getter from './getter.cjs';
import * as markers from './markers.cjs';
import { DEBUG } from './markers.cjs';
import minified, { DEBUG as minifiedDebug } from './minified.cjs';
import tagged, { DEBUG as taggedDebug } from './tagged.cjs';
import mixed, { DEBUG as mixedDebug } from './mixed.cjs';
import { DEBUG as consumedDebug, read } from './consumed.cjs';
import direct, { DEBUG as directDebug } from './direct.cjs';
import { parser } from './barrel.js';
import { DEBUG as renamedDebug } from './renamed.cjs';
import { lib, ns, readValue } from './node.mjs';
import { version } from './node.cjs';
import { version as shadowed } from './shadowed.cjs';
import * as conditional from './conditional.cjs';
import { DEBUG as conditionalDebug } from './conditional.cjs';

assert.equal(babel.value, 42);
assert.equal(value, 1);
assert.equal(getter.get(), 'default');
if (DEBUG) throw new Error('named import');
if (markers.DEBUG) throw new Error('namespace import');
// All five reads below should inline as false.
assert.equal(minified.DEBUG, false);
assert.equal(minifiedDebug, false);
assert.equal(tagged.DEBUG, false);
assert.equal(taggedDebug, false);
assert.equal(mixedDebug, false);
assert.equal(mixed.value, 'inner');
assert.equal(consumedDebug, true);
assert.equal(read(), 23);
if (directDebug) throw new Error('direct default');
if (renamedDebug) throw new Error('re-exported default');
if (conditionalDebug) throw new Error('unrelated named import');
assert.equal(direct.parse(), 42);
assert.equal(parser.parse(), 43);

// Each namespace uses its barrel's interop mode in both directions.
assert.equal(ns.default.used(), 1);
assert.equal(readValue(), 2);

// The .mjs barrel imports the whole exports object, even with both markers.
lib.install(function () {
  this.version = 2;
});
lib.update();
assert.equal(version, 2);
assert.equal(shadowed, 'Module');

// Without an own default, the namespace default is the exports object.
assert.equal(conditional.default.parse(), 44);
