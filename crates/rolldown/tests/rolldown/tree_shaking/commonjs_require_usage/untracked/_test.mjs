import fs from 'node:fs';
import assert from 'node:assert';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const code = fs
  .readdirSync(dist, { recursive: true })
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf-8'))
  .join('\n');

assert.doesNotMatch(code, /tracked-dead/);
for (const name of [
  'untracked',
  'send',
  'computed-key',
  'in-operator',
  'object-rest',
  'reassigned-let',
  'write-through',
  'delete-through',
  'read-before-declaration',
  'exported-binding',
  'typeof-read',
  'assigned-later',
  'logical',
  'spread',
  'for-in',
  'numeric-key',
  'regex-key',
]) {
  assert.ok(code.includes(`"${name}-unread"`), `${name} keeps its unread export`);
}
await import('./dist/main.js');
