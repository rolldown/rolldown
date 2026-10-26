import { assertCorpusCase } from '../../../../_test_helpers/commonjs-hoisting.mjs';

assertCorpusCase(import.meta.dirname, {
  wrappers: 6,
  stdout: '["object","object","object","object","object"]\n',
});
