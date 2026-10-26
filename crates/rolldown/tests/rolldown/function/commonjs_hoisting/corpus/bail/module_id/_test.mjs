import { assertCorpusCase } from '../../../../../_test_helpers/commonjs-hoisting.mjs';

assertCorpusCase(import.meta.dirname, {
  wrappers: 1,
  stdout: '"string"\n',
  crossCheck: 'module.id is a webpack registry fact; rolldown has no equivalent value',
});
