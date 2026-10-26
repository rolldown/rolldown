import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.join(import.meta.dirname, 'dist');
const code = fs
  .readdirSync(dist, { recursive: true })
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf8'))
  .join('\n');
assert.ok(!code.includes('__commonJSMin('), 'mod.cjs and other.cjs must hoist');

const mod = await import('./dist/main.js');
// Under CommonJS output, `import()` can give the exports object only as `default`.
const exports = 'value' in mod ? mod : mod.default;
assert.strictEqual(exports.a, 1);
assert.strictEqual(exports.f(), 'f');
assert.strictEqual(exports.value, 'other');
