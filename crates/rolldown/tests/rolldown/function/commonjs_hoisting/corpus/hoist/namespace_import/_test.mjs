import { assertCorpusCase } from '../../../../../_test_helpers/commonjs-hoisting.mjs';

assertCorpusCase(import.meta.dirname, {
  wrappers: { hoisting: 0, default: 1 },
  stdout: '{"a":1,"b":2}\n',
});
