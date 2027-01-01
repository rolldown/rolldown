import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

import { Example } from './dist/main.js';

assert.equal(Example.result, 'LIVE_eval_only_import');
assert.doesNotMatch(readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8'), /DEAD_eval/);
