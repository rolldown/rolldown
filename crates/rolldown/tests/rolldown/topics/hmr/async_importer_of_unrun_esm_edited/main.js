import assert from 'node:assert';
import './trigger.js';

globalThis.loadY = () => require('./dep.js').d;
globalThis.loadX = () => import('./x.js');

process.on('beforeExit', () => assert.ok(globalThis.__async_importer_of_unrun_esm_edited));
