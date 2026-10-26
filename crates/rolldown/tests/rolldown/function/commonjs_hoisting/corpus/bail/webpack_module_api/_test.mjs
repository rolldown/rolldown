import { assertCorpusCase } from '../../../../../_test_helpers/commonjs-hoisting.mjs';

assertCorpusCase(import.meta.dirname, {
  wrappers: { hoisting: 0, default: 1 },
  stdout: '',
  error: 'ReferenceError',
  crossCheck: 'webpack-specific API, no rolldown equivalent',
});
