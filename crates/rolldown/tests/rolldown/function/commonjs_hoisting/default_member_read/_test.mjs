import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const code = fs.readFileSync(path.join(import.meta.dirname, 'dist/main.js'), 'utf8');
assert.ok(!code.includes('__commonJSMin('), 'mod.cjs must hoist');
assert.ok(!code.includes('__exportAll('), 'no code reads the exports object');
await import('./dist/main.js');
