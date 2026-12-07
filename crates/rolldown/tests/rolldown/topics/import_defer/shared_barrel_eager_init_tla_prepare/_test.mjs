import assert from 'node:assert/strict';

const { result } = await import('./dist/main.js');
assert.deepEqual(result, {
  rest: [1, 2, 3, 4],
  log: [
    'h0',
    'h1',
    'h2',
    'g0',
    'g1',
    'g2',
    'f0',
    'f1',
    'f2',
    'f3',
    'trigger:5',
    'runner-body',
    'before_t0',
    't0-body',
    'in-runner:t0=0',
  ],
});
