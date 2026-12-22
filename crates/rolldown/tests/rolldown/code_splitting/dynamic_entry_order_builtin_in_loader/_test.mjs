import assert from 'node:assert/strict';
const { routes } = await import('./dist/main.js');
assert.deepEqual(routes, ['route(router(context))', 'router(context)']);
