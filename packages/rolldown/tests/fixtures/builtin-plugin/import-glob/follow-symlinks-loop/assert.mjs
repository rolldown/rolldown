// @ts-nocheck
import assert from 'node:assert';
import { modules } from './dist/main';

// As in vite, the link is followed once, and not again where it is met inside its own target.
assert.deepStrictEqual(Object.keys(modules), [
  './dir/a.js',
  './dir/sub/b.js',
  './dir/sub/loop/a.js',
  './dir/sub/loop/sub/b.js',
]);
