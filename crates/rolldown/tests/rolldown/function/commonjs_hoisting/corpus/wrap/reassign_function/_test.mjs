import { assertCorpusCase } from '../../../../../_test_helpers/commonjs-hoisting.mjs';

assertCorpusCase(import.meta.dirname, { wrappers: 1, stdout: '["hi x","HI X"]\n' });
