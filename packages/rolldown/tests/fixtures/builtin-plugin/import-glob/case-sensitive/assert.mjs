import assert from 'node:assert';
import {
  caseInsensitiveModules,
  caseInsensitiveNamedModules,
  caseInsensitiveNegatedModules,
  caseSensitiveModules,
} from './dist/main';

assert.strictEqual(caseSensitiveModules['./dir/data-test.js'], 'data-test');
assert.strictEqual(caseSensitiveModules['./dir/DATA-other.js'], undefined);

assert.strictEqual(caseInsensitiveModules['./dir/data-test.js'], 'data-test');
assert.strictEqual(caseInsensitiveModules['./dir/DATA-other.js'], 'DATA-OTHER');

assert.strictEqual(caseInsensitiveNegatedModules['./dir/data-test.js'], 'data-test');
assert.strictEqual(caseInsensitiveNegatedModules['./dir/DATA-other.js'], undefined);

assert.deepStrictEqual(Object.keys(caseInsensitiveNamedModules), [
  './dir/DATA-other.js',
  './dir/data-test.js',
]);
