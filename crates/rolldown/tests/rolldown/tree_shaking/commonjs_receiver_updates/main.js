import assert from 'node:assert/strict';
import direct from './direct.cjs';
import './replace.js';
import bulk from './bulk.cjs';
import computed from './computed.cjs';
import local from './local.cjs';
import setters from './setters.cjs';
import inherited from './inherited.cjs';
import external from './external.cjs';
import indirect from './indirect.cjs';
import values from './values.cjs';
import unused from './unused.cjs';
import safe from './safe.cjs';
import methods from './methods.cjs';
import { x, DEBUG } from './named.cjs';
import { used } from './barrel.js';
import inheritedHook from './super.cjs';
import attached from './attached.cjs';
import surrogate from './surrogate.cjs';
import custom from './custom.cjs';
import internal from './internal.cjs';
import aliased from './aliased.cjs';
import passed from './passed.cjs';
import self from './self.cjs';
import * as defaultBarrel from './default_barrel.js';
import barrelAliased from './barrel_aliased.cjs';
import barrelReadonly from './barrel_readonly.cjs';
import barrelNsReadonly from './barrel_ns_readonly.cjs';
import barrelNsDefault from './barrel_ns_default.cjs';
import barrelReassigned from './barrel_reassigned.cjs';
import condWrite from './cond_write.cjs';
import spreadAssign from './spread_assign.cjs';
import getterValues from './getter_values.cjs';
import './eval_alias.js';
import selfAssign from './self_assign.cjs';
import selfReadonly from './self_readonly.cjs';
import rebindWrap from './rebind_wrap.cjs';
import * as nsDyn from './ns_dyn.cjs';
import nsDynLib from './ns_dyn.cjs';
import * as nsNestedDef from './ns_nested_default.cjs';
import nsNestedDefLib from './ns_nested_default.cjs';
import selfDefault from './self_default.cjs';
import coercionLib from './coercion.cjs';
import returnExports from './return_exports.cjs';
import * as starIndBarrel from './star_independent_barrel.js';
import starIndLib from './star_independent.cjs';
import staticCallLib from './static_call.cjs';
import rebindStore from './rebind_store.cjs';
import * as starLocalBarrel from './star_local_barrel.js';
import { api as starLocalApi } from './star_local_barrel.js';
import starLocalDefault from './star_local_default.cjs';
import starLocalNamed from './star_local_named.cjs';
import * as starNsAliasBarrel from './star_ns_alias_barrel.js';
import starNsAliasLib from './star_ns_alias.cjs';
import * as starReexportStoreBarrel from './star_reexport_store_barrel.js';
import starReexportStored from './star_reexport_stored.cjs';
import rebindSetter from './rebind_setter.cjs';
import rebindArrayKey from './rebind_array_key.cjs';

assert.equal(direct.hook(), 42);
assert.equal(direct.n, 2);
assert.equal(bulk.hook(), 42);
assert.equal(bulk.n, 3);
assert.equal(computed.run(), 42);
assert.equal(computed.n, 3);
local.hook();
assert.equal(local.n, 2);

Object.defineProperty(external, 'port', {
  set(value) {
    this.n = value;
  },
});
setters.go(4);
inherited.go(5);
external.go(6);
assert.equal(setters.n, 4);
assert.equal(inherited.n, 5);
assert.equal(external.n, 6);

indirect.install();
indirect.hook.call(indirect);
assert.equal(indirect.n, 2);
run(indirect);
assert.equal(indirect.n, 3);
function run(obj) {
  obj.hook();
}

assert.equal(values.isWin, process.platform === 'win32');
assert.equal(values.platform, process.platform === 'win32' ? 'win' : 'other');
assert.equal(typeof values.KEY, 'symbol');
assert.equal(values.h(), 7);
assert.equal(values.LIMIT, 10);
assert.equal(unused.log(), 7);

safe.log = noop;
safe.log();
function noop() {}
safe.log = function () {};
safe.log();
safe.log = console.log.bind(console);
function install() {
  safe.log = () => 8;
}
install();
assert.equal(safe.log(), 8);
assert.equal(safe.LIMIT, 11);

const key = ['log'].pop();
assert.equal(methods[key](), 7);
assert.equal(methods.default(), 8);
assert.equal(methods.LIMIT, 12);

if (DEBUG) throw new Error('unreachable');
assert.equal(x, 42);
assert.equal(used, 42);

// The arrow captures the object returned by super() without spelling out this.
class Base {
  constructor() {
    return inheritedHook;
  }
  getConfig() {
    this.n++;
    return this._cfg;
  }
}
class Derived extends Base {
  field = (inheritedHook.hook = () => super.getConfig());
}
new Derived();
assert.equal(inheritedHook.run(), 42);
assert.equal(inheritedHook.n, 2);

// The writer uses a forwarder. The computed call uses the original object.
const added = ['added'].pop();
assert.equal(attached[added](), 42);
assert.equal(attached.n, 2);

assert.equal(surrogate['\uD800'](), 42);
assert.equal(surrogate.n, 2);
assert.equal(surrogate.LIMIT, 13);

console.custom = {
  bind() {
    return function () {
      this.n++;
      return this._cfg;
    };
  },
};
custom.log = console.custom.bind(console);
delete console.custom;
assert.equal(custom.run(), 42);
assert.equal(custom.n, 2);

internal.install(function () {
  this.n++;
});
internal.run();
assert.equal(internal.n, 2);

const alias = aliased;
alias.hook = function () {
  this.n++;
};
const hook = ['hook'].pop();
aliased[hook]();
assert.equal(aliased.n, 2);

// Another importer installed this method through a function argument.
passed[hook]();
assert.equal(passed.n, 2);

self[hook]();
assert.equal(self.n, 2);

const barrelAlias = defaultBarrel.aliased;
barrelAlias.hook = function () {
  this.n++;
};
barrelAliased[hook]();
assert.equal(barrelAliased.n, 2);
barrelAliased.hook();
assert.equal(barrelAliased.n, 3);

const barrelReadAlias = defaultBarrel.readonly;
assert.equal(typeof barrelReadAlias.hook, 'function');
assert.equal(barrelReadAlias.LIMIT, 14);
barrelReadonly[hook]();
assert.equal(barrelReadonly.LIMIT, 14);

selfAssign[hook]();
assert.equal(selfAssign.n, 2);

assert.equal(selfReadonly[hook](), 15);
assert.equal(selfReadonly.LIMIT, 15);

const nsReadAlias = defaultBarrel.nsReadonly;
assert.equal(typeof nsReadAlias.hook, 'function');
assert.throws(() => {
  nsReadAlias.LIMIT = 99;
}, TypeError);
assert.equal(barrelNsReadonly.LIMIT, 16);

const nsDefaultAlias = defaultBarrel.nsDefault;
assert.equal(typeof nsDefaultAlias.hook, 'function');
Object.assign(nsDefaultAlias.default, { n: 2 });
assert.equal(barrelNsDefault.n, 2);

let reassignedAlias = defaultBarrel.reassigned;
function readReassigned() {
  return reassignedAlias.LIMIT;
}
assert.equal(readReassigned(), 17);
reassignedAlias = { LIMIT: 0 };
Object.assign(reassignedAlias, { LIMIT: 99 });
assert.equal(readReassigned(), 99);
assert.equal(barrelReassigned.LIMIT, 17);

(process.argv.length >= 0 ? condWrite : {}).n = 2;
assert.equal(condWrite.n, 2);

Object.assign(...[].slice(0), spreadAssign, { n: 2 });
spreadAssign.hook();
assert.equal(spreadAssign.n, 2);

Object.values(getterValues);
getterValues.hook();
assert.equal(getterValues.n, 2);

let wrapAlias = rebindWrap;
assert.equal(wrapAlias.n, 1);
wrapAlias = { inner: wrapAlias };
wrapAlias.inner.n = 2;
assert.equal(rebindWrap.n, 2);

const nsDynAlias = nsDyn;
assert.equal(typeof nsDynAlias.hook, 'function');
const defKey = ['default'].pop();
nsDynAlias[defKey].n = 2;
assert.equal(nsDynLib.n, 2);

const nsDefAlias = nsNestedDef.default;
assert.equal(typeof nsDefAlias.hook, 'function');
nsDefAlias.default.value = 2;
assert.equal(nsNestedDefLib.n, 2);

selfDefault.update();
assert.equal(selfDefault.n, 2);

assert.equal(+coercionLib, 42);
coercionLib.hook();
assert.equal(coercionLib.n, 2);

const retAlias = returnExports;
assert.equal(typeof retAlias.get, 'function');
const retObj = retAlias.get();
retObj.n = 2;
returnExports.hook();
assert.equal(returnExports.n, 2);

const starIndAlias = starIndBarrel;
assert.equal(starIndAlias.n, 100);
assert.equal(starIndAlias.default.n, 0);
starIndAlias.default.n = 2;
assert.equal(starIndAlias.default.n, 2);
assert.equal(starIndLib.LIMIT, 18);

const staticCallAlias = defaultBarrel.staticCall;
assert.equal(typeof staticCallAlias.hook, 'function');
assert.equal(staticCallAlias.LIMIT, 19);
staticCallLib.other = function () {
  this.LIMIT++;
};
staticCallAlias.hook();
assert.equal(staticCallLib.LIMIT, 19);

let storeAlias = rebindStore;
assert.equal(storeAlias.n, 1);
storeAlias = {};
storeAlias.current = rebindStore;
storeAlias.current.n = 2;
assert.equal(rebindStore.n, 2);

starLocalBarrel.default.n = 2;
assert.equal(starLocalDefault.n, 2);

const starLocalApiAlias = starLocalApi;
assert.equal(starLocalApiAlias.n, 1);
starLocalApiAlias.n = 2;
assert.equal(starLocalNamed.n, 2);

const starNsAlias = starNsAliasBarrel;
assert.equal(typeof starNsAlias.api, 'object');
starNsAlias.api.n = 2;
assert.equal(starNsAliasLib.n, 2);

starReexportStoreBarrel.default.current = starReexportStored;
starReexportStoreBarrel.default.current.n = 2;
assert.equal(starReexportStored.n, 2);

Object.defineProperty(Object.prototype, 'installCjsReceiver', {
  configurable: true,
  set(_) {
    this.current = rebindSetter;
  },
});
try {
  let setterAlias = rebindSetter;
  assert.equal(setterAlias.n, 1);
  setterAlias = { current: { n: 0 } };
  setterAlias.installCjsReceiver = true;
  setterAlias.current.n = 2;
  assert.equal(rebindSetter.n, 2);
} finally {
  delete Object.prototype.installCjsReceiver;
}

Object.defineProperty(Array.prototype, '00', {
  configurable: true,
  value: rebindArrayKey,
});
try {
  let arrayKeyAlias = rebindArrayKey;
  assert.equal(arrayKeyAlias.n, 1);
  arrayKeyAlias = [{ n: 0 }];
  arrayKeyAlias['00'].n = 2;
  assert.equal(rebindArrayKey.n, 2);
} finally {
  delete Array.prototype['00'];
}
