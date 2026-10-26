import { assertCorpusCase } from '../../../_test_helpers/commonjs-hoisting.mjs';

assertCorpusCase(import.meta.dirname, {
  wrappers: 4,
  stdout: 'function function Object function custom 2\n',
});
