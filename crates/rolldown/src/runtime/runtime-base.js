export var __create = Object.create;
export var __defProp = Object.defineProperty;
// A third argument `1` keeps a `name` member that the class defines with a computed static key,
// such as `static [key]() {}` when `key` is 'name'. Such a member replaces the default name, which
// is a string. `desc` is only a local variable.
export function __name(target, value, onlyDefault, desc) {
  return onlyDefault && (desc = Object.getOwnPropertyDescriptor(target, 'name')) && typeof desc.value != 'string'
    ? target
    : Object.defineProperty(target, 'name', { value, configurable: true });
}
export var __getOwnPropDesc = Object.getOwnPropertyDescriptor;
export var __getOwnPropNames = Object.getOwnPropertyNames;
export var __getProtoOf = Object.getPrototypeOf;
export var __hasOwnProp = Object.prototype.hasOwnProperty;
export var __esm = (fn, res, err) =>
  () => {
    if (err) throw err[0];
    try {
      return (fn && (res = (0, fn[__getOwnPropNames(fn)[0]])((fn = 0))), res);
    } catch (e) {
      throw ((err = [e]), e);
    }
  };
export function __esmMin(fn, res, err) {
  return () => {
    if (err) throw err[0];
    try {
      return (fn && (res = fn((fn = 0))), res);
    } catch (e) {
      throw ((err = [e]), e);
    }
  };
}
// Evaluates `fn` using ECMAScript's `InnerModuleEvaluation`, `AsyncModuleExecutionFulfilled`, and `AsyncModuleExecutionRejected`.
// The optional `deps` callback starts the generated dependency calls synchronously in source order.
// Per module record `m`:
//   s  state: 0 not started, 1 visiting (on the stack), 2 async pending, 3 done
//   i  DFS index, a  DFS ancestor index, r  cycle root (set when the module leaves the stack)
//   o  async evaluation order, non-zero while the module is async pending
//   n  pending async dependencies, p  async parents, t  has a top-level `await` of its own
//   e  evaluation error, c  promise of a cycle root for outside callers, [[TopLevelCapability]]
//   (y and z settle it)
//   w  dynamic import waiters with their request order
export var __esmAsync = /* @__PURE__ */ (() => {
  var __asyncIndex = 0,
    __asyncOrder = 0,
    __asyncImportOrder = 0,
    __asyncCurrent,
    __asyncStack = [],
    __asyncPromise = Promise,
    __asyncResult = (root) =>
      root.c ||
      (root.c = new __asyncPromise((res, rej) => {
        if (!root.o) return res();
        root.y = res;
        root.z = rej;
      })),
    __asyncSettleImports = (m) => {
      if (!m.w) return;
      for (var [resolve, reject] of m.w.sort((a, b) => a[2] - b[2])) {
        if (m.e) reject(m.e[0]);
        else resolve();
      }
      m.w = void 0;
    },
    // ExecuteAsyncModule: runs the body up to its first `await`, then settles the module
    __asyncStart = async (m) => {
      try {
        await m.f();
      } catch (e) {
        return __asyncFail(m, e);
      }
      __asyncDone(m);
    },
    // GatherAvailableAncestors: the parents whose last pending dependency is `m`, including the
    // parents of a synchronous one, which finishes in the same step
    __asyncGather = (m, list) => {
      for (var x of m.p)
        if (!(x.r || x).e && !--x.n && (list.push(x), !x.t))
          __asyncGather(x, list);
    },
    // AsyncModuleExecutionFulfilled: runs the ready parents in the order their async evaluation
    // started; a synchronous one runs now, one with a top-level `await` starts
    __asyncDone = (m) => {
      if (m.s == 3) return;
      m.s = 3;
      m.o = 0;
      __asyncSettleImports(m);
      if (m.y) m.y();
      var list = [];
      __asyncGather(m, list);
      for (var x of list.sort((a, b) => a.o - b.o)) {
        if (x.s == 3) continue;
        if (x.t) __asyncStart(x);
        else {
          try {
            x.f();
          } catch (e) {
            __asyncFail(x, e);
            continue;
          }
          x.s = 3;
          x.o = 0;
          __asyncSettleImports(x);
          if (x.y) x.y();
        }
      }
    },
    // AsyncModuleExecutionRejected: fails the module and every async parent with the error
    __asyncFail = (m, e) => {
      if (m.s == 3) return;
      m.s = 3;
      m.e = [e];
      __asyncSettleImports(m);
      if (m.z) m.z(e);
      for (var x of m.p) __asyncFail(x, e);
    };
  return (fn, deps) => {
    var m = { s: 0, p: [], f: typeof fn == 'function' ? fn : fn[__getOwnPropNames(fn)[0]] };
    m.t = m.f instanceof __asyncStart.constructor;
    var evaluate = (returnResult) => {
      var parent = __asyncCurrent,
        x;
      // a failed module throws its error whenever it is reached again
      if (m.e) throw m.e[0];
      if (!m.s) {
        var start = __asyncStack.length;
        m.s = 1;
        m.i = m.a = ++__asyncIndex;
        m.n = 0;
        __asyncStack.push(m);
        __asyncCurrent = m;
        try {
          if (deps) deps();
          __asyncCurrent = parent;
          if (m.n || m.t) {
            // a module with a pending async dependency waits; one without runs its body now
            m.o = ++__asyncOrder;
            if (!m.n) __asyncStart(m);
          } else m.f();
        } catch (e) {
          __asyncCurrent = parent;
          // Record the failed subtree even if a CommonJS caller catches the error.
          for (x of __asyncStack.splice(start)) {
            x.s = 3;
            x.e = [e];
            __asyncSettleImports(x);
          }
          throw e;
        }
        if (m.a == m.i) {
          // `m` is the root of the cycle it leaves the stack with
          do {
            x = __asyncStack.pop();
            x.r = m;
            x.s = x.o ? 2 : 3;
            if (x !== m && x.w) {
              m.w = (m.w || []).concat(x.w);
              x.w = void 0;
            }
          } while (x != m);
          if (!m.o) __asyncSettleImports(m);
        }
      }
      var root = m.r;
      if (!root) {
        // An import of a module still on the DFS stack updates the importer's ancestor index.
        if (m.a < parent.a) parent.a = m.a;
        root = m;
      } else if (root.e) throw root.e[0];
      // Evaluate: outside callers share the cycle root's promise, which settles with the root.
      // A later call after a failure throws the cached error above.
      if (!parent) return returnResult ? __asyncResult(root) : void 0;
      // a parent counts the dependency while the root is pending
      if (root.o) {
        parent.n++;
        root.p.push(parent);
      }
    };
    return (dynamic) => {
      if (!dynamic) return evaluate(true);
      var error = m.e || (m.r && m.r.e);
      if (error) return __asyncPromise.reject(error[0]);
      if (m.r) return __asyncResult(m.r);
      return new __asyncPromise((resolve, reject) => {
        var waiter = [resolve, reject, ++__asyncImportOrder];
        if (m.s) {
          (m.w ||= []).push(waiter);
          return;
        }
        __asyncPromise.resolve().then(() => {
          try {
            if (m.e) throw m.e[0];
            if (!m.s) evaluate(false);
            var root = m.r;
            if (root.e) throw root.e[0];
            if (root.o) (root.w ||= []).push(waiter);
            else resolve();
          } catch (e) {
            reject(e);
          }
        });
      });
    };
  };
})();
export var __commonJS = (cb, mod) => () => {
  if (!mod) try {
    (0, cb[__getOwnPropNames(cb)[0]])((mod = { exports: {} }).exports, mod, mod.exports);
    cb = null;
  } finally { if (cb) mod = void 0; }
  return mod.exports;
};
export function __commonJSMin(cb, mod) {
  return () => {
    if (!mod) try {
      cb((mod = { exports: {} }).exports, mod, mod.exports);
      cb = null;
    } finally { if (cb) mod = void 0; }
    return mod.exports;
  };
}
// `__exportAll` creates a module namespace object with the shape of a native one. The object has
// a null prototype, and it accepts no new properties. If `flags & 1` is set, the object has no
// `Symbol.toStringTag`. If `flags & 2` is set, the object stays open (it accepts new properties),
// because a later `__reExport` adds properties to it.
// `__exportAll` creates the object with `Object.setPrototypeOf({}, null)`. V8 keeps the properties
// of an object from `{ __proto__: null }` in a hash table (dictionary mode), which is slow to read.
// See internal-docs/runtime-helpers/implementation.md
export function __exportAll(all, flags) {
  let target = Object.setPrototypeOf({}, null);
  for (var name in all) {
    Object.defineProperty(target, name, { get: all[name], enumerable: true });
  }
  if (!(flags & 1)) {
    Object.defineProperty(target, Symbol.toStringTag, { value: 'Module' });
  }
  return flags & 2 ? target : Object.preventExtensions(target);
}
// See internal-docs/runtime-helpers/implementation.md
export function __copyProps(to, from, except, desc) {
  if ((from && typeof from === 'object') || typeof from === 'function') {
    for (let key of Object.getOwnPropertyNames(from)) {
      if (!Object.prototype.hasOwnProperty.call(to, key) && key !== except) {
        desc = Object.getOwnPropertyDescriptor(from, key);
        Object.defineProperty(to, key, {
          get: desc && desc.get && !desc.configurable ? desc.get : () => from[key],
          enumerable: !desc || desc.enumerable,
        });
      }
    }
  }
  return to;
}
export function __reExport(target, mod, secondTarget) {
  return __copyProps(target, mod, 'default'), secondTarget && __copyProps(secondTarget, mod, 'default');
}
export function __toESM(mod, isNodeMode, target) {
  target = mod != null ? Object.create(Object.getPrototypeOf(mod)) : {};
  return __copyProps(
    // `__esModule` alone is not enough: the module must own a `default` (#10360).
    isNodeMode || !mod || !mod.__esModule || !Object.prototype.hasOwnProperty.call(mod, 'default')
      ? Object.defineProperty(target, 'default', { value: mod, enumerable: true })
      : target,
    mod,
  );
}
export function __toCommonJS(mod) {
  return Object.prototype.hasOwnProperty.call(mod, 'module.exports')
    ? mod['module.exports']
    : __copyProps(Object.defineProperty({}, '__esModule', { value: true }), mod);
}
// Reads a named export of a CommonJS module as Node does for `import`: only an own property, and `undefined` when its getter throws.
export function __cjsExport(mod, key) {
  if (Object.prototype.hasOwnProperty.call(mod, key))
    try {
      return mod[key];
    } catch (e) {}
}
// `__share*`: the registry behind `codeSplitting.experimentalInlineCommonChunks`. A chunk factory
// is registered under its record id by every file that carries it; the first registration wins,
// `__share_require` runs the winning factory once and hands every reader the same exports object.
// See internal-docs/inline-common-chunks/implementation.md.
export var __share_factories = /* @__PURE__ */ __create(null);
export var __share_records = /* @__PURE__ */ __create(null);
export var __share = (id, factory) => {
  if (!(id in __share_factories)) __share_factories[id] = factory;
};
export var __share_require = (id) => {
  var record = __share_records[id];
  if (record) {
    // A failed factory rethrows the same value on every read, including `undefined`; a factory
    // that is still running hands back its partially filled exports object.
    if (record.failed) throw record.error;
    return record.exports;
  }
  var factory = __share_factories[id];
  if (!factory) throw new Error('Shared chunk "' + id + '" was not registered before it was required.');
  record = __share_records[id] = { exports: {}, failed: false, error: void 0 };
  try {
    factory(record.exports);
  } catch (error) {
    record.failed = true;
    record.error = error;
    throw error;
  }
  return record.exports;
};
export var __share_export = (target, all) => {
  for (var name in all) __defProp(target, name, { get: all[name], enumerable: true });
};
export var __toBinaryNode = (base64) => new Uint8Array(Buffer.from(base64, 'base64'));
export var __toBinary = /* @__PURE__ */ (() => {
  var table = new Uint8Array(128);
  for (var i = 0; i < 64; i++) {
    table[i < 26 ? i + 65 : i < 52 ? i + 71 : i < 62 ? i - 4 : i * 4 - 205] = i;
  }
  return (base64) => {
    var n = base64.length,
      bytes = new Uint8Array((((n - (base64[n - 1] == '=') - (base64[n - 2] == '=')) * 3) / 4) | 0);
    for (var i = 0, j = 0; i < n; ) {
      var c0 = table[base64.charCodeAt(i++)],
        c1 = table[base64.charCodeAt(i++)];
      var c2 = table[base64.charCodeAt(i++)],
        c3 = table[base64.charCodeAt(i++)];
      bytes[j++] = (c0 << 2) | (c1 >> 4);
      bytes[j++] = (c1 << 4) | (c2 >> 2);
      bytes[j++] = (c2 << 6) | c3;
    }
    return bytes;
  };
})();
// See internal-docs/runtime-helpers/implementation.md.
var __requireESMCache;
export function __requireESM(mod) {
  __requireESMCache ||= new WeakMap();
  var value = __requireESMCache.get(mod);
  if (value) return value;
  value = __toCommonJS(mod);
  __requireESMCache.set(mod, value);
  return value;
}
