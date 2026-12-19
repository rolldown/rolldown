import './polyfill.js';
export * from 'ext';
globalThis.order.push('lib');
globalThis.libLoaded = true;
