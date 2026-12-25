import assert from 'node:assert/strict';
import './early.js';
import db, * as dbNs from './db.cjs';
import { readUnmutated } from './early_unmutated.js';
import unmutated from './unmutated.cjs';

db.connect(42);
assert.equal(db.url, 42);
assert.equal(dbNs.default.url, 42);
// Sibling property not deleted still drops `.default`
assert.equal(db.always.ok, true);
// Control: unmutated CJS module imported by multiple ESM modules still drops `.default`
assert.equal(readUnmutated(), true);
assert.equal(unmutated.always.ok, true);
