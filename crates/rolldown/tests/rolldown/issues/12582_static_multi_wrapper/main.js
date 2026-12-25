import assert from 'node:assert/strict';
import './ns_barrel_early.js';
import nsBarrelDb, * as nsBarrelDbNs from './ns_barrel_db.cjs';
import './ns_hop_early.js';
import nsHopDb, * as nsHopDbNs from './ns_hop_db.cjs';
import './computed_call_early.js';
import computedCallDb, * as computedCallDbNs from './computed_call_db.cjs';
import './computed_call_ns_early.js';
import computedCallNsDb, * as computedCallNsDbNs from './computed_call_ns_db.cjs';
import './valueof_call_early.js';
import valueOfCallDb, * as valueOfCallDbNs from './valueof_call_db.cjs';
import { readClean } from './clean_early.js';
import cleanDb from './clean_db.cjs';

// 1. Named barrel import of `export * as ns` destructuring `default`
nsBarrelDb.url = 42;
assert.equal(nsBarrelDb.url, 42);
assert.equal(nsBarrelDbNs.default.url, 42);

// 2. Multi-hop `export { ns as ns2 }` with computed read `ns2[k]`
nsHopDb.url = 43;
assert.equal(nsHopDb.url, 43);
assert.equal(nsHopDbNs.default.url, 43);

// 3. Computed method call `db[k]()` returning exports object (`valueOf`)
computedCallDb.url = 44;
assert.equal(computedCallDb.url, 44);
assert.equal(computedCallDbNs.default.url, 44);

// 4. Computed method call `ns.default[k]()` returning exports object
computedCallNsDb.url = 45;
assert.equal(computedCallNsDb.url, 45);
assert.equal(computedCallNsDbNs.default.url, 45);

// 5. Non-computed `db.valueOf()` returning exports object
valueOfCallDb.url = 46;
assert.equal(valueOfCallDb.url, 46);
assert.equal(valueOfCallDbNs.default.url, 46);

// Control: plain computed property read `db[k]` (not a call, not a namespace) still drops `.default`
assert.equal(readClean().ok, true);
assert.equal(cleanDb.always.ok, true);
