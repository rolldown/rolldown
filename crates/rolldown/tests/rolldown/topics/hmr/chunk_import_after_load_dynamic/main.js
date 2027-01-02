import assert from 'node:assert';
import './hmr.js';

globalThis.loadRoute = () => import('./route.js');

process.on('beforeExit', () => assert.ok(globalThis.__chunk_import_after_load_dynamic));
