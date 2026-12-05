import assert from 'node:assert';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const dir = path.dirname(fileURLToPath(import.meta.url));
const file = path.join(dir, 'dist', 'main.js');
const code = `
  globalThis.order = [];
  const file = ${JSON.stringify(file)};
  const fs = await import('node:fs');
  const src = fs.readFileSync(file, 'utf8');
  let mod;
  if (src.includes('require(')) {
    const { createRequire } = await import('node:module');
    mod = createRequire(file)(file);
  } else {
    const { pathToFileURL } = await import('node:url');
    mod = await import(pathToFileURL(file).href);
  }
  process.stdout.write(JSON.stringify({ order: globalThis.order, e1: mod.e1, hasE0: mod.keys.includes('e0') }));
`;
const result = JSON.parse(
  execFileSync(process.execPath, ['--input-type=module', '-e', code], { encoding: 'utf8' }),
);

assert.deepStrictEqual(result, { order: ['ext0', 'ext1'], e1: 1, hasE0: true });
