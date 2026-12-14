import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const entry = fileURLToPath(new URL('./dist/main.js', import.meta.url));
const result = spawnSync(process.execPath, [entry], { encoding: 'utf8' });
assert.equal(result.status, 0, result.stderr || result.error?.message);
assert.equal(result.stdout, 'get,own\n');
