import assert from 'node:assert/strict';
import db, * as dbNs from './db.cjs';
import conditional, * as conditionalNs from './conditional.cjs';
import deleted from './deleted.cjs';
import escapedExports from './escaped_exports.cjs';
import reassignedModule from './reassigned_module.cjs';
import afterReturn from './after_return.cjs';
import logicalAssign from './logical_assign.cjs';
import barrelDefault, * as barrel from './barrel.js';
import * as starBarrel from './barrel_star.js';
import reexport, * as reexportNs from './reexport.cjs';
import conditionalReexport from './conditional_reexport.cjs';
import definePropLeak, * as definePropLeakNs from './define_prop_leak.cjs';
import definePropExportsLeak from './define_prop_exports_leak.cjs';
import definePropDiscarded from './define_prop_discarded.cjs';
import './early_delete.cjs';
import earlyTarget, * as earlyTargetNs from './early_target.cjs';
import earlyReexport, * as earlyReexportNs from './early_reexport.cjs';
import moduleValueOf from './module_valueof.cjs';
import './multi_fwd_early.js';
import multiFwdDb, * as multiFwdDbNs from './multi_fwd_db.cjs';
import './multi_rev_early.js';
import multiRevVia, * as multiRevViaNs from './multi_rev_via.cjs';
import './multi_escape_early.js';
import multiEscapeDb, * as multiEscapeDbNs from './multi_escape_db.cjs';
import unconditional, * as unconditionalNs from './unconditional.cjs';
import unconditionalReexport, * as unconditionalReexportNs from './unconditional_reexport.cjs';

// 1. Function-assigned export via default import, ns.default, barrels, and DirectCjsReexport
db.connect('postgres://localhost/app');
assert.equal(db.url, 'postgres://localhost/app');
assert.equal(dbNs.default.url, 'postgres://localhost/app');
assert.equal(barrelDefault.url, 'postgres://localhost/app');
assert.equal(barrel.default.url, 'postgres://localhost/app');
assert.equal(barrel.db.url, 'postgres://localhost/app');
assert.equal(barrel.dbNs.default.url, 'postgres://localhost/app');
assert.equal(starBarrel.db.url, 'postgres://localhost/app');
assert.equal(starBarrel.dbNs.default.url, 'postgres://localhost/app');
assert.equal(reexport.url, 'postgres://localhost/app');
assert.equal(reexportNs.default.url, 'postgres://localhost/app');

// Control: unconditional top-level exports still drop `.default`
assert.equal(db.always.ok, true);
assert.equal(dbNs.default.always.ok, true);
assert.equal(barrel.default.always.ok, true);
assert.equal(barrel.db.always.ok, true);
assert.equal(starBarrel.db.always.ok, true);
assert.equal(reexport.always.ok, true);
assert.equal(reexportNs.default.always.ok, true);

// 2. Conditional assignment
conditional.set('https://example.com');
assert.equal(conditional.url, 'https://example.com');
assert.equal(conditionalNs.default.url, 'https://example.com');
assert.equal(conditional.always.value, 1);
assert.equal(conditionalNs.default.always.value, 1);

// 3. Deleted on init (direct, via `module.exports`, via `this`, and via escaped `exports`)
deleted.url = 'restored';
assert.equal(deleted.url, 'restored');
deleted.viaModule = 'restored-module';
assert.equal(deleted.viaModule, 'restored-module');
deleted.viaThis = 'restored-this';
assert.equal(deleted.viaThis, 'restored-this');
escapedExports.url = 'after-escape';
assert.equal(escapedExports.url, 'after-escape');

// 4. `module.exports = ...` replaces exports object
reassignedModule.set('replaced');
assert.equal(reassignedModule.url, 'replaced');

// 5. Export after top-level return
afterReturn.set('after-return');
assert.equal(afterReturn.url, 'after-return');

// 6. Logical assignment (`&&=`) does not define property on init
logicalAssign.url = 'logical';
assert.equal(logicalAssign.url, 'logical');

// 7. Conditional CJS re-export where active branch does not define the property on init
conditionalReexport.set('from-fallback');
assert.equal(conditionalReexport.onlyInPrimary, 'from-fallback');

// 8. `Object.defineProperty` return value escapes (`module.exports` and `exports`)
definePropLeak.connect(42);
assert.equal(definePropLeak.url, 42);
assert.equal(definePropLeakNs.default.url, 42);
definePropExportsLeak.connect(43);
assert.equal(definePropExportsLeak.url, 43);
// Control: discarded `Object.defineProperty(module.exports, ...)` still drops `.default`
assert.equal(definePropDiscarded.always.ok, true);

// 9. Early non-static consumer deletes export before `__toESM` runs (direct & via forwarder)
earlyTarget.connect(42);
assert.equal(earlyTarget.url, 42);
assert.equal(earlyTargetNs.default.url, 42);
assert.equal(earlyReexport.url, 42);
assert.equal(earlyReexportNs.default.url, 42);

// 10. Opaque mutation via `module.valueOf().exports`
moduleValueOf.connect(42);
assert.equal(moduleValueOf.url, 42);

// 11. Static ESM consumer mutates/escapes shared exports object before another `__toESM` runs
multiFwdDb.connect(42);
assert.equal(multiFwdDb.url, 42);
assert.equal(multiFwdDbNs.default.url, 42);
assert.equal(multiFwdDb.always.ok, true);

multiRevVia.connect(43);
assert.equal(multiRevVia.url, 43);
assert.equal(multiRevViaNs.default.url, 43);
assert.equal(multiRevVia.always.ok, true);

multiEscapeDb.connect(44);
assert.equal(multiEscapeDb.url, 44);
assert.equal(multiEscapeDbNs.default.url, 44);

// Control: unmutated CJS module imported directly and via DirectCjsReexport still drops `.default`
assert.equal(unconditional.always.ok, true);
assert.equal(unconditionalNs.default.always.ok, true);
assert.equal(unconditionalReexport.always.ok, true);
assert.equal(unconditionalReexportNs.default.always.ok, true);
