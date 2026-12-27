import assert from 'node:assert';
import { modules } from './dist/main';

assert.deepStrictEqual(Object.keys(modules), ['./dir/a.js']);
