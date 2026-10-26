import assert from 'node:assert';
import { STS } from './aws.cjs';
import './consumer.cjs';
import './esm_global_write.js';
import './esm_global_write_cross.js';
// The only statement of `verdict.cjs` runs `verdict_dep.cjs`, and `verdict_check.cjs` also runs
// it. Thus `verdict.cjs` has a side effect, and it runs `verdict_dep.cjs` before the write of
// `verdictGlobal`.
import './verdict.cjs';
import './verdict_setup.js';
import './verdict_check.cjs';

assert.strictEqual(STS, 'sts');
assert.deepStrictEqual(globalThis.log, [
  'effect',
  'ext',
  'effect_in_list',
  'try',
  'block',
  'iterator',
  'convert',
  'compound',
  'proto',
  'late=false',
  'shared=false',
  'cycle={}',
  'verdict=false',
]);
