import fs from 'node:fs';
import assert from 'node:assert';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const code = fs
  .readdirSync(dist, { recursive: true })
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf-8'))
  .join('\n');

// A top-level `this` does not stop the removal of an export that no code reads.
assert.doesNotMatch(code, /-dead/);
await import('./dist/main.js');
