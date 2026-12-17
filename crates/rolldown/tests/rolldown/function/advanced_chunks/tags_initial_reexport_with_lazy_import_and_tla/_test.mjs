import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const entry = fileURLToPath(new URL('./dist/main.js', import.meta.url));
const result = spawnSync(process.execPath, [entry], { encoding: 'utf8', timeout: 5000 });
assert.equal(result.status, 0, result.stderr);
assert.deepEqual(result.stdout.trim().split('\n').sort(), ['1 2', '3']);
