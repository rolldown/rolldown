globalThis.pending = import('./empty.js');
throw new Error('importer failed');
