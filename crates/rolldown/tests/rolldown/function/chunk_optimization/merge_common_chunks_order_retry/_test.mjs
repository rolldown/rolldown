import assert from 'node:assert/strict';
import { readdirSync } from 'node:fs';
import { join } from 'node:path';

const files = readdirSync(join(import.meta.dirname, 'dist')).filter((file) => file.endsWith('.js'));
assert.equal(
  files.length,
  3,
  `\`a.js\` and \`b.js\` should merge into \`main.js\`, got: ${files.join(', ')}`,
);

globalThis.mergeOrderLog = [];
await import('./dist/main.js');
assert.deepEqual(globalThis.mergeOrderLog, ['a', 'b']);
