// The required modules have no side effects, and no other code runs them. Thus these statements
// go. `tree.cjs` also goes with `tree_leaf.cjs`, which only `tree.cjs` requires.
var b = require('./b');
var pkg = require('pure-pkg');
var tree = require('./tree.cjs');

// These statements stay.
require('./effect.cjs');
require('ext');
// One statement with two records stays when one required module has side effects.
(require('./empty.cjs'), require('./effect_in_list.cjs'));
var tryCatch = require('./try_catch.cjs');
var earlyReturn = require('./early_return.cjs');
var earlyReturnPlain = require('./early_return_plain.cjs');
var block = require('./block.cjs');
// A use of the result can run code of a module with no side effects, so these statements stay.
const [unusedItem] = require('./iterator.cjs');
String(require('./convert.cjs'));
// `compound.cjs` has a side effect.
require('./compound.cjs');
// The setter of the prototype runs for `exports.foo = 1`.
require('./proto.cjs');

// A `require()` call sets the time of the first run of a module. When another call can run the
// module later, the first call stays, also when the module has no side effects.
// - Another call runs `late.cjs` after the write of `lateGlobal`.
require('./late.cjs');
globalThis.lateGlobal = 1;
(globalThis.log ||= []).push('late=' + require('./late.cjs').isSet);
// - `owner.cjs` runs `shared.cjs`, and another call runs `shared.cjs` after the write.
require('./owner.cjs');
globalThis.sharedGlobal = 1;
(globalThis.log ||= []).push('shared=' + require('./shared.cjs').isSet);
// - The order of the first calls sets which module of the cycle sees partial exports.
require('./cycle_a.cjs');
(globalThis.log ||= []).push('cycle=' + JSON.stringify(require('./cycle_b.cjs')));
