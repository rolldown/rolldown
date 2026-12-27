import assert from 'node:assert/strict';
import * as barrel from './barrel.js';
import barrelLib from './barrel_lib.cjs';
import nestedLib from './nested_lib.cjs';
import nsLib from './ns_lib.cjs';
import assignLib from './assign_lib.cjs';
import chainedAliasLib from './chained_alias_lib.cjs';
import selfAssign from './self_assign.cjs';
import selfDefine from './self_define.cjs';
import selfChained from './self_chained.cjs';
import moduleExportsAlias from './module_exports_alias.cjs';
import secondArg from './second_arg.cjs';
import typeofSafe from './typeof_safe.cjs';

const key = ['hook'].pop();

// Case 1: Alias of a barrel namespace export (both dynamic and static calls)
const alias = barrel.lib;
alias.hook = function () {
  this.n++;
  return this._cfg;
};
assert.equal(barrelLib[key](), 42);
assert.equal(barrelLib.n, 2);
assert.equal(barrelLib.hook(), 42);
assert.equal(barrelLib.n, 3);

// Nested barrel namespace export alias
const nestedAlias = barrel.sub.lib;
nestedAlias.hook = function () {
  this.n++;
};
nestedLib[key]();
assert.equal(nestedLib.n, 2);

// Re-exported namespace default alias (export * as ns from './ns_lib.cjs')
const nsAlias = barrel.ns.default;
nsAlias.hook = function () {
  this.n++;
};
nsLib[key]();
assert.equal(nsLib.n, 2);

// Barrel export mutated via Object.assign through alias (no method call)
const assignAlias = barrel.assignLib;
Object.assign(assignAlias, { n: 2 });
assert.equal(assignLib.n, 2);

// Chained importer alias mutated via Object.assign
const chained1 = barrel.chainedAliasLib;
const chained2 = chained1;
Object.assign(chained2, { n: 2 });
assert.equal(chainedAliasLib.n, 2);

// Unrelated CJS re-export from the same barrel stays inlined
assert.equal(barrel.safe.LIMIT, 101);

// Case 2: Local `exports` alias passed to Object.assign
selfAssign[key]();
assert.equal(selfAssign.n, 2);

// Local `exports` alias passed to Object.defineProperty
selfDefine.hook();
assert.equal(selfDefine.n, 2);

// Chained local `exports` alias
selfChained[key]();
assert.equal(selfChained.n, 2);

// Local `module.exports` alias passed to Object.assign
moduleExportsAlias[key]();
assert.equal(moduleExportsAlias.n, 2);

// `exports` passed as non-first argument
secondArg.hook();
assert.equal(secondArg.n, 2);

// Non-escaping `typeof exports` check still allows inlining
assert.equal(typeofSafe.LIMIT, 102);
