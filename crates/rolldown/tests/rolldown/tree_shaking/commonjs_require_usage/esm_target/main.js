import assert from 'node:assert';
import * as fullThenNarrow from './full_then_narrow.js';

const esmMember = require('./esm_member.js');
assert.strictEqual(esmMember.keep, 'esm-member-keep');

assert.strictEqual(require('./esm_direct.js').keep, 'esm-direct-keep');

const { keep: esmDestructureKeep } = require('./esm_destructure.js');
assert.strictEqual(esmDestructureKeep, 'esm-destructure-keep');

const esmCalled = require('./esm_called.js');
assert.strictEqual(esmCalled.method(), 'esm-called');

// `this` is the object that `require()` returns.
const esmCalledThis = require('./esm_called_this.js');
assert.strictEqual(esmCalledThis.method(), 'esm-called-this-other');

// `require()` returns the `module.exports` export.
assert.strictEqual(require('./esm_module_exports.js').keep, 'esm-module-exports-keep');

assert.strictEqual(require('./esm_star_commonjs.js').fromCommonjs, 'star-source-from-commonjs');

// `default` is the whole `module.exports` of a CommonJS module.
assert.strictEqual(require('./esm_reexport_cjs.js').default.whole, 'reexported-cjs-whole');

// Each forwarded name needs the statement that initializes its source module.
const esmForward = require('./esm_forward.js');
assert.strictEqual(esmForward.forwarded, 'forward-source-forwarded');
assert.strictEqual(esmForward.fromStar, 'star-esm-source-from-star');

// Two narrow reads of one namespace keep the getters of both names.
assert.strictEqual(require('./esm_two_narrow.js').a, 'esm-two-narrow-a');
const lateTwoNarrow = await import('./late_two_narrow.js');
assert.strictEqual(lateTwoNarrow.b, 'esm-two-narrow-b');

assert.strictEqual(require('./esm_safe_constant.js').keep, 'esm-safe-constant-keep');

// The JSON object keeps the property read by the direct require call.
assert.strictEqual(require('./data.json').keep, 'json-keep');

require('./esm_unused.js');
assert.strictEqual(globalThis.esmUnusedEvaluated, true);

// A narrow namespace that a later module reads as a whole value.
assert.strictEqual(require('./narrow_then_full.js').a, 'narrow-then-full-a');
const { keys } = await import('./late_escape.js');
assert.deepStrictEqual(keys, ['a', 'b']);

// A whole namespace that a later `require()` reads narrowly.
assert.deepStrictEqual(Object.keys(fullThenNarrow), ['a', 'b']);
const lateRequire = await import('./late_require.js');
assert.strictEqual(lateRequire.a, 'full-then-narrow-a');
