import assert from 'node:assert';
import { value } from './reexporter.js';

assert.strictEqual(value, 'forwarded-value');
assert.strictEqual(globalThis.otherKeep, 'other-keep');
