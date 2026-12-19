import assert from 'node:assert';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const dir = path.dirname(fileURLToPath(import.meta.url));

function runEntry(entryName) {
  const file = path.join(dir, 'dist', `${entryName}.js`);
  const src = fs.readFileSync(file, 'utf8');
  const isCjs = src.includes('require(');
  const code = isCjs
    ? `
      globalThis.order = [];
      const { createRequire } = await import('node:module');
      const mod = createRequire(${JSON.stringify(file)})(${JSON.stringify(file)});
      process.stdout.write(JSON.stringify({ order: globalThis.order, mod }));
    `
    : `
      globalThis.order = [];
      const mod = await import(${JSON.stringify(pathToFileURL(file).href)});
      process.stdout.write(JSON.stringify({ order: globalThis.order, mod: { ...mod } }));
    `;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', code], { encoding: 'utf8' }),
  );
}

const e0 = runEntry('e0');
assert.deepStrictEqual(e0.order, ['x0', 'x1', 'm4', 'e0']);
assert.deepStrictEqual(e0.mod, { m4_x0: 'x0', x1_v: 'x1' });

const e1 = runEntry('e1');
assert.deepStrictEqual(e1.order, ['x0', 'x1', 'm4', 'e1']);
assert.deepStrictEqual(e1.mod, { m4_x0: 'x0', x0_v: 'x0', x1_v: 'x1' });
