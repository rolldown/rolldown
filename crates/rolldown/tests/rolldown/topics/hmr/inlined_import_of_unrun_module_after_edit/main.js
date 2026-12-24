import assert from 'node:assert';
import './trigger.js';

// The require() makes dep.js a wrapped module that runs only when called.
globalThis.loadY = () => require('./dep.js').d;
globalThis.loadX = () => import('./x.js');

process.on('beforeExit', () => assert.ok(globalThis.__inlined_import_of_unrun_module_after_edit));
