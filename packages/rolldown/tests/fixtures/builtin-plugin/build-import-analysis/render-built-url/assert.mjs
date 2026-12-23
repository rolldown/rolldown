// @ts-nocheck
import assert from 'node:assert';
import { foo, fooFromThen } from './dist/main';

assert.strictEqual(foo, 100);
assert.strictEqual(fooFromThen, 100);
