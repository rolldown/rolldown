import assert from 'node:assert';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const dir = path.dirname(fileURLToPath(import.meta.url));
const file = path.join(dir, 'dist', 'main.js');
const code = `
  globalThis.order = [];
  const file = ${JSON.stringify(file)};
  const { createRequire } = await import('node:module');
  const mod = createRequire(file)(file);
  process.stdout.write(JSON.stringify({ order: globalThis.order, e1: mod.e1 }));
`;
const result = JSON.parse(
  execFileSync(process.execPath, ['--input-type=module', '-e', code], { encoding: 'utf8' }),
);

assert.deepStrictEqual(result, { order: ['setup', 'ext0', 'ext1', 'ns:true'], e1: 1 });
