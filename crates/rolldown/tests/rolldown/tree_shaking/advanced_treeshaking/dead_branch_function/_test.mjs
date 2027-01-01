import assert from 'node:assert';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.resolve(import.meta.dirname, 'dist');
const output = fs
  .readdirSync(dist)
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf-8'))
  .join('\n');

await import('./dist/main.js');

assert.deepStrictEqual(globalThis.log, [
  'withBlock_undefined',
  'noBlock_ReferenceError',
  'mixed_undefined_undefined',
  'unused_done',
  'asyncGen_ReferenceError_ReferenceError',
  'lexicalConflict_ReferenceError',
  'catchParam_ReferenceError',
  'dualDecl_ReferenceError',
  'tryWrapped_undefined',
]);
assert.ok(!output.includes('DEAD_'), output);
