import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import './dist/main.js';

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.doesNotMatch(
  code,
  /UNUSED|exports\.(?:parse|answer) = (?:parse|answer);|exports\.x = 1|import_react\.default\./,
);
assert.equal(code.match(/assert\.equal\(false, false\)/g)?.length, 6);
assert.equal(code.match(/assert\.equal\(1, 1\)/g)?.length, 2);
