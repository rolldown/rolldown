import assert from 'node:assert';
import { file, files, negated } from './dist/main';

assert.deepStrictEqual(Object.keys(file), ['/pages/page-a.js']);
assert.deepStrictEqual(Object.keys(files), ['/pages/page-a.js', '/pages/page-b.js']);
assert.deepStrictEqual(Object.keys(negated), ['./pages/other.js', './pages/page-a.js']);
