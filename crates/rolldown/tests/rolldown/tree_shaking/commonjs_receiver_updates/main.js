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
import barrelNsDefault from './barrel_ns_default.cjs';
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
import * as starLocalBarrel from './star_local_barrel.js';
import starLocalDefault from './star_local_default.cjs';
import * as starNsAliasBarrel from './star_ns_alias_barrel.js';
import starNsAliasLib from './star_ns_alias.cjs';
import * as starNsInstallBarrel from './star_ns_install_barrel.js';
import starNsInstallLib from './star_ns_install.cjs';
import * as starDefaultCallBarrel from './star_default_call_barrel.js';
import starDefaultCallLib from './star_default_call.cjs';
import aliasProtoMethod from './alias_proto_method.cjs';
import aliasProtoGetter from './alias_proto_getter.cjs';
import * as nsDefaultGetterNs from './ns_default_getter.cjs';
import nsDefaultGetterLib from './ns_default_getter.cjs';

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
assert.equal(methods[key], methods.log);
const dynRead = methods[key];
assert.equal(dynRead, methods.log);
assert.equal(methods.log(), 7);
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
const barrelChained = barrelAlias;
assert.equal(typeof barrelAlias.hook, 'function');
barrelChained.hook = function () {
  this.n++;
};
barrelAliased[hook]();
assert.equal(barrelAliased.n, 2);
barrelAliased.hook();
assert.equal(barrelAliased.n, 3);

const barrelReadAlias = defaultBarrel.readonly;
const barrelReadChained = barrelReadAlias;
assert.equal(typeof barrelReadAlias.hook, 'function');
assert.equal(barrelReadChained.LIMIT, 14);
barrelReadonly[hook]();
assert.equal(barrelReadonly.LIMIT, 14);

selfAssign[hook]();
assert.equal(selfAssign.n, 2);

assert.equal(selfReadonly[hook](), 15);
assert.equal(selfReadonly.LIMIT, 15);

const nsDefaultAlias = defaultBarrel.nsDefault;
assert.equal(typeof nsDefaultAlias.hook, 'function');
Object.assign(nsDefaultAlias.default, { n: 2 });
assert.equal(barrelNsDefault.n, 2);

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

starLocalBarrel.default.n = 2;
assert.equal(starLocalDefault.n, 2);

let starNsReceiver;
function pickStarNs() {
  starNsReceiver = starNsAlias.api;
}
const starNsAlias = starNsAliasBarrel;
assert.equal(typeof starNsAlias.api, 'object');
pickStarNs();
starNsReceiver.n = 2;
assert.equal(starNsAliasLib.n, 2);

function installMutatingHook(obj) {
  obj.hook = function () {
    this.n = 2;
  };
}
const starNsInstallAlias = starNsInstallBarrel;
assert.equal(typeof starNsInstallAlias, 'object');
installMutatingHook(starNsInstallAlias.lib);
starNsInstallLib.hook();
assert.equal(starNsInstallLib.n, 2);

installMutatingHook(starDefaultCallLib);
starDefaultCallBarrel.default[hook]();
assert.equal(starDefaultCallLib.n, 2);

function installProtoGetter() {
  protoMethodAlias.__defineGetter__('n', () => 2);
}
const protoMethodAlias = aliasProtoMethod;
installProtoGetter();
aliasProtoMethod.hook();
assert.equal(aliasProtoMethod.n, 2);

Object.defineProperty(Object.prototype, '__cjsAliasTestGetter', {
  configurable: true,
  get() {
    this.n = 2;
  },
});
const protoGetterAlias = aliasProtoGetter;
assert.equal(typeof protoGetterAlias, 'object');
protoGetterAlias.__cjsAliasTestGetter;
aliasProtoGetter.hook();
assert.equal(aliasProtoGetter.n, 2);

const nsDefaultGetterAlias = nsDefaultGetterNs.default;
assert.equal(typeof nsDefaultGetterAlias, 'object');
nsDefaultGetterAlias.__cjsAliasTestGetter;
nsDefaultGetterLib.hook();
assert.equal(nsDefaultGetterLib.n, 2);
delete Object.prototype.__cjsAliasTestGetter;
