import assert from 'node:assert/strict';
import { readdirSync } from 'node:fs';
import { join } from 'node:path';

const files = readdirSync(join(import.meta.dirname, 'dist')).filter((file) => file.endsWith('.js'));
assert.equal(
  files.length,
  4,
  `\`setup.js\` should merge into \`main.js\`, got: ${files.join(', ')}`,
);

globalThis.mergeOrderLog = [];
await import('./dist/main.js');
assert.deepEqual(globalThis.mergeOrderLog, ['shared', 'setup']);
await globalThis.loadRoute();
assert.deepEqual(globalThis.mergeOrderLog, ['shared', 'setup']);
