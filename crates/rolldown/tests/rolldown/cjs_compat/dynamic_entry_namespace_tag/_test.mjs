import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import * as path from 'node:path';

const require = createRequire(import.meta.url);
const main = require('./dist/main.cjs');

const expectSymbols = globalThis.__configName !== 'no-symbols';

function assertModuleTag(ns, expected) {
  assert.equal(
    Object.prototype.toString.call(ns),
    expected ? '[object Module]' : '[object Object]',
  );
}

const namedNs = await main.loadNamed();
assert.deepEqual({ ...namedNs }, { a: 1 });
assertModuleTag(namedNs, expectSymbols);

const externalStarNs = await main.loadExternalStar();
assert.equal(externalStarNs.sep, path.sep);
assertModuleTag(externalStarNs, expectSymbols);

// Like Rollup, a chunk without exports has no tag.
assertModuleTag(await main.loadEmpty(), false);
