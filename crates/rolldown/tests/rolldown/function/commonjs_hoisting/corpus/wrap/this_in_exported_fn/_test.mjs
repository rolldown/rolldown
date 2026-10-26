import { assertCorpusCase } from '../../../../../_test_helpers/commonjs-hoisting.mjs';

assertCorpusCase(import.meta.dirname, {
  wrappers: 1,
  stdout: '5\n',
  bug: 'CommonJS tree shaking removes `exports.b = 5`, which `a` reads through `this`. The bug exists also with hoisting off, and `treeshake.commonjs: false` prints 5',
});
