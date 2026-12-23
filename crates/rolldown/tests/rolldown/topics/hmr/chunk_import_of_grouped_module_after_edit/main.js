import assert from 'node:assert';
import './trigger.js';

globalThis.loadA = () => import('./a.js');
globalThis.loadB = () => import('./b.js');

process.on('beforeExit', () => assert.ok(globalThis.__chunk_import_of_grouped_module_after_edit));
