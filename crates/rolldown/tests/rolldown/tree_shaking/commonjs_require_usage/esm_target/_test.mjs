import fs from 'node:fs';
import assert from 'node:assert';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const code = fs
  .readdirSync(dist, { recursive: true })
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf-8'))
  .join('\n');

// An unread export keeps neither its value nor a namespace getter.
assert.doesNotMatch(code, /dead/);
for (const name of [
  'esm-called-this-other',
  'esm-module-exports-unread',
  'esm-star-commonjs-unread',
  'json-other',
]) {
  assert.ok(code.includes(`"${name}"`), `keeps ${name}`);
}
// A constant that is always inlined keeps its getter, because the inclusion step does not mark
// it as used. See internal-docs/commonjs-require-tracking/implementation.md.
assert.match(code, /safeUnread: \(\) => 1/);
await import('./dist/main.js');
