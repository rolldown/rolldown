import assert from 'node:assert';
import { imported } from './shared.js';

assert.strictEqual(require('./first.js').value, 'shared-first');
assert.strictEqual(require('./second.js').value, 'shared-second');
assert.strictEqual(imported, 'shared-imported');
// The inclusion pass finds this importer late, inside its fixpoint.
const late = await import('./late.js');
assert.strictEqual(late.value, 'shared-late');
