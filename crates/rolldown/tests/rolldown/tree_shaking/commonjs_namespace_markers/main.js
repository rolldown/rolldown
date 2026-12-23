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
import { lib, ns, readForwardedFromJs, readForwardedInNode, readValue } from './node.mjs';
import { version } from './node.cjs';
import { version as shadowed } from './shadowed.cjs';
import * as conditional from './conditional.cjs';
import { DEBUG as conditionalDebug } from './conditional.cjs';
import reexportBabel, * as reexportBabelNs from './reexport_babel.cjs';
import forwarded, { DEBUG as forwardedDebug } from './reexport_outer.cjs';
import * as forwardedNs from './reexport_outer.cjs';
import condReexport, * as condReexportNs from './reexport_conditional.cjs';
import sideEffectReexport from './reexport_side_effect.cjs';
import esmReexport from './reexport_esm.cjs';
import plainReexport, * as plainReexportNs from './reexport_plain.cjs';
import markersReexport from './reexport_markers.cjs';
import markerOnlyForwarded from './reexport_marker_only_side_effect.cjs';
import guardedForwarded from './reexport_guarded.cjs';
import chainedForwarded from './reexport_chained.cjs';
import fallbackInterop from './reexport_fallback_interop.cjs';
import exportsRebindInterop from './reexport_exports_rebind_interop.cjs';
import escapedAssignInterop from './reexport_escaped_assign.cjs';
import addsDefault from './reexport_adds_default.cjs';
import addsMarker from './reexport_adds_marker.cjs';
import cycle from './cycle_a.cjs';

assert.equal(babel.value, 42);
assert.equal(value, 1);
assert.equal(reexportBabel.value, 42);
assert.equal(reexportBabelNs.default.value, 42);
assert.equal(reexportBabelNs.value, 1);
assert.deepEqual(readForwardedInNode(), [1, 1, 1, 1]);
assert.equal(forwarded.x, 42);
assert.equal(forwardedNs.default.x, 42);
assert.deepEqual(readForwardedFromJs(), [42, 42]);
if (forwardedDebug) throw new Error('forwarded named');
assert.equal(condReexport.value, 'inner');
assert.equal(condReexportNs.default.value, 'inner');
assert.equal(condReexportNs.value, 'outer');
assert.equal(sideEffectReexport.value, 42);
assert.equal(globalThis.__cjsReexportSideEffect, true);
assert.equal(esmReexport.value, 42);
assert.equal(plainReexport.value, 1);
assert.equal(plainReexportNs.default.value, 1);
assert.equal(markerOnlyForwarded.used, 1);
assert.equal(globalThis.__markerOnlyForwarderRan, true);
assert.equal(guardedForwarded.used, 1);
assert.equal(globalThis.__guardedForwarderRan, true);
assert.equal(chainedForwarded.used, 1);
assert.equal(fallbackInterop.value, 42);
assert.equal(exportsRebindInterop.value, 42);
assert.equal(escapedAssignInterop.value, 42);
assert.equal(addsDefault.used, 42);
assert.equal(addsMarker.used, 42);
assert.deepEqual(cycle, {});
assert.equal(getter.get(), 'default');
if (DEBUG) throw new Error('named import');
if (markers.DEBUG) throw new Error('namespace import');
// All six reads below should inline as false.
assert.equal(markersReexport.DEBUG, false);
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
