import fs from 'node:fs';
import assert from 'node:assert';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const code = fs
  .readdirSync(dist, { recursive: true })
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf-8'))
  .join('\n');

assert.ok(code.includes('"evaluated-unread"'));
assert.ok(code.includes('"entry-target-unread"'));
assert.ok(code.includes('"proto-import-unread"'));
assert.ok(code.includes('"proto-require-unread"'));
assert.ok(code.includes('"regex-write-unread"'));
await import('./dist/main.js');
