import assert from 'node:assert/strict';
import { ns } from './edge.js';
import * as edge from './edge.js';

assert.equal(ns.missing, undefined);
assert.equal(edge.ambigNs.x, undefined);
assert.deepEqual(globalThis.__ran, ['db', 'db_ambig']);
