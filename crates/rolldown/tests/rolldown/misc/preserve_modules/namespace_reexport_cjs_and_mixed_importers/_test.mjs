import assert from 'node:assert/strict';

import * as esmModule from './dist/esm.js';
import {
  cjsNs,
  cjsReexportNamed,
  cjsReexportNs,
  def,
  esmDef,
  esmNamed,
  esmNs,
  esmNsFromConsumer,
} from './dist/main.js';

// ESM module keeps exact entry signature and single namespace identity across importers
assert.deepEqual(Object.keys(esmModule).sort(), ['bump', 'default', 'named']);
assert.equal(esmNs, esmModule);
assert.equal(esmNsFromConsumer, esmModule);
assert.equal(def, 'default-value');
assert.equal(esmDef, 'default-value');
assert.equal(esmNamed, 1);
esmModule.bump();
assert.equal(esmNs.named, 2);
assert.equal(esmNsFromConsumer.named, 2);

// CJS module keeps its __toESM namespace
assert.equal(cjsNs.x, 7);
assert.deepEqual(cjsNs.default, { x: 7 });

// ESM module re-exporting CJS while another chunk imports the CJS interop binding
// must not leak `import_cjs` into its observed namespace
assert.deepEqual(Object.keys(cjsReexportNs), ['x']);
assert.equal(cjsReexportNs.x, 7);
assert.equal(cjsReexportNamed, 7);
