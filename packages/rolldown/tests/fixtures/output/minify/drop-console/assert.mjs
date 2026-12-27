import assert from 'assert';
import { a, second } from './dist/main';

assert.strictEqual(a, 1000);
assert.strictEqual(second, 7);
