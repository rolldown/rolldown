globalThis.events.push('main');

globalThis.loaded = Promise.all([import('./direct.js'), import('./outer.js')]);
