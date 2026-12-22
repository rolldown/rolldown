import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
assert.equal(require('./dist/hello.cjs')(), 'hello');
assert.equal(require('./dist/main.cjs')().default(), 'hello');
