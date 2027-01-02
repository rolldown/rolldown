import assert from 'node:assert';
import './trigger.js';

globalThis.loadX = () => require('./x.js').d;
globalThis.loadQ = () => import('./q.js');

process.on('beforeExit', () => assert.ok(globalThis.__async_importer_pulled_then_dep_edited));
