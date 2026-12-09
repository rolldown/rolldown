// `boom.js` throws after this module, so `d.js` is not evaluated when the call runs it.
globalThis.loaded = import('./d.js');
