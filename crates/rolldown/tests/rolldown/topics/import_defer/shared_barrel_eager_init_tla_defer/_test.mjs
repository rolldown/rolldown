import assert from 'node:assert/strict';

const { result } = await import('./dist/main.js');
assert.deepEqual(result, {
  rest: [1, 2, 3, 4, 5],
  log: [
    'g0',
    'g1',
    'g2',
    'f0',
    'f1',
    'f2',
    'f3',
    'runner-body',
    'in-runner:ERR:TypeError:A deferred module or a module that it imports is evaluating',
    'trigger:5',
  ],
});
