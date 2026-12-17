import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const entry = fileURLToPath(new URL('./dist/main.js', import.meta.url));
const output = execFileSync(process.execPath, [entry], { encoding: 'utf8' });
const d = '{"default":{"x":"inner"},"x":"outer"}';

assert.equal(output.trim(), `babel ${d}\nmid ${d}\nnode ${d}`);
