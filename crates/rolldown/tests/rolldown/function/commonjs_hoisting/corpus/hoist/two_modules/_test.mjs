import { assertCorpusCase } from '../../../../../_test_helpers/commonjs-hoisting.mjs';

assertCorpusCase(import.meta.dirname, { wrappers: { hoisting: 0, default: 2 }, stdout: '[1,2]\n' });
