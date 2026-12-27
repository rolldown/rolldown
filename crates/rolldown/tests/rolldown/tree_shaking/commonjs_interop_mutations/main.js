import assert from 'node:assert/strict';
import local, { DEBUG as localDebug } from './local.cjs';
import logical, { DEBUG as logicalDebug } from './logical.cjs';
import enabled, { DEBUG as namedDebug } from './enabled.cjs';
import * as coalesced from './coalesced.cjs';
import './mutate.mjs';

local.DEBUG = true;
logical.DEBUG = true;
assert.equal(localDebug, true);
assert.equal(logicalDebug, true);

// A logical assignment can also enable the marker.
assert.equal(enabled.DEBUG, true);
assert.equal(namedDebug, false);
assert.equal(coalesced.default.DEBUG, true);
assert.equal(coalesced.DEBUG, false);

// Evaluate the non-Node imports after the Node importer changes the exports.
await import('./check.js');
