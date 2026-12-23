import assert from 'node:assert/strict';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';

const require = createRequire(import.meta.url);
const expectSymbols = globalThis.__configName !== 'no-symbols';

// Load default-only entry first (populates __toESMCached without bit 2), then load namespace entry
// and deferred namespace consumer (hits __toESMCached with bit 2).
const defaultFirst = require('./dist/default-first.js');
assert.deepEqual(defaultFirst.getDefault(), { v: 99 });
// Reading a non-configurable default getter that calls `Object.preventExtensions(this)` seals
// the cached view before the namespace entry arrives.
assert.equal(defaultFirst.getSealedDefault(), 42);

const nsSecond = require('./dist/ns-second.js');
const lazyNs = defaultFirst.getLazyNs();
const lazySealedNs = defaultFirst.getLazySealedNs();

assert.strictEqual(nsSecond.ns, lazyNs);
assert.equal(nsSecond.ns.v, 99);
assert.equal(
  Object.prototype.toString.call(nsSecond.ns),
  expectSymbols ? '[object Module]' : '[object Object]',
);
assert.deepEqual(
  Object.getOwnPropertyDescriptor(nsSecond.ns, Symbol.toStringTag),
  expectSymbols
    ? { value: 'Module', writable: false, enumerable: false, configurable: false }
    : undefined,
);

// Non-extensible cached view must not throw on upgrade and must keep shared identity & value.
assert.strictEqual(nsSecond.sealedNs, lazySealedNs);
assert.equal(nsSecond.sealedNs.default, 42);
assert.equal(Object.isExtensible(nsSecond.sealedNs), false);

// External loaded inside an import-defer closure with an unused `* as unused` specifier must
// omit bit 2 so a non-configurable default getter still observes `[object Object]`.
globalThis.__deferDeadInitCount = 0;
const deferDead = require('./dist/defer-dead.js');
assert.equal(globalThis.__deferDeadInitCount, 0);
assert.equal(deferDead.readDeferredDeadDefault(), '[object Object]');
assert.equal(globalThis.__deferDeadInitCount, 1);
if ((globalThis.__configName ?? 'default') === 'default') {
  const code = fs.readFileSync(path.join(import.meta.dirname, 'dist', 'defer-dead.js'), 'utf8');
  assert.match(code, /__toESMCached\("ext-defer-dead",\s*require\("ext-defer-dead"\)\)/);
  assert.doesNotMatch(
    code,
    /__toESMCached\("ext-defer-dead",\s*require\("ext-defer-dead"\),\s*[23]\)/,
  );
}
