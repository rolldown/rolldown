import assert from 'node:assert';
import './trigger.js';

// Never called before the edit: the three chunks stay unloaded.
globalThis.loadAll = () =>
  Promise.all([import('./dep.js'), import('./dep-cjs.cjs'), import('./page.js')]);

process.on('beforeExit', () => assert.ok(globalThis.__chunk_import_after_edit));
