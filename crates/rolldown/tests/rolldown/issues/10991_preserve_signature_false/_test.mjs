import assert from 'node:assert/strict';

globalThis.events = [];
const { load } = await import('./dist/main.js');
const ns = await load();
assert.deepEqual(Object.keys(ns), []);
assert.deepEqual(globalThis.events, ['base:helper']);
