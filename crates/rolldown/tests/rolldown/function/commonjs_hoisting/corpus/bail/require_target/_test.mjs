import { assertCorpusCase } from '../../../../../_test_helpers/commonjs-hoisting.mjs';

assertCorpusCase(import.meta.dirname, { wrappers: { hoisting: 1, default: 2 }, stdout: '7\n' });
