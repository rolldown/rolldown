import assert from 'node:assert/strict';
// Visiting the unused forwarder first must still expose the star exports.
import unused from './forward/index.cjs';
import * as barrel from './barrel.js';
import { lib, computed, noop } from './bindings.js';
import direct from './direct.cjs';
import other from './computed.cjs';
import safe from './safe.cjs';
import nested from './nested.cjs';
import tag, { DEBUG } from './tag.cjs';
import { version, isUnbound } from './version.cjs';

assert.equal(barrel.get(), 42);

function update() {
  this.version = 2;
}
lib.install(update);
lib.update();
assert.equal(direct.version, 2);
computed.update = update;
computed[['update'].pop()]();
assert.equal(other.version, 2);

safe.log = noop;
safe.log();
safe.run();
assert.equal(safe.LIMIT, 10);
assert.equal(nested.default.parse(), 42);
assert.equal(nested.LIMIT, 11);

if (DEBUG) throw new Error('unreachable named import');
if (tag.DEBUG) throw new Error('unreachable default import');
assert.equal(version, 12);
assert.equal(isUnbound(), true);
