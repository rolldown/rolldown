import assert from 'node:assert';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const dir = path.dirname(fileURLToPath(import.meta.url));
const e2File = path.join(dir, 'dist', 'e2.js');
const isStrict = fs.readFileSync(e2File, 'utf8').includes('init_');
const code = `
  globalThis.trace = [];
  const { createRequire } = await import('node:module');
  try {
    createRequire(${JSON.stringify(e2File)})(${JSON.stringify(e2File)});
    process.stdout.write(JSON.stringify({ ok: true, trace: globalThis.trace }));
  } catch (err) {
    process.stdout.write(JSON.stringify({ ok: false, name: err.name, trace: globalThis.trace }));
  }
`;
const result = JSON.parse(
  execFileSync(process.execPath, ['--no-warnings', '--input-type=module', '-e', code], {
    encoding: 'utf8',
  }),
);

if (isStrict) {
  assert.deepStrictEqual(result, { ok: true, trace: ['h', 'e2:1'] });
} else {
  assert.deepStrictEqual(result, { ok: false, name: 'TypeError', trace: [] });
}
