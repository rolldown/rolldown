import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import './dist/main.js';

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.doesNotMatch(code, /UNUSED|throw new Error|exports\.(?:parse|answer) = (?:parse|answer);/);
assert.equal(code.match(/assert\.equal\(false, false\)/g)?.length, 5);
