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
      process.stdout.write(JSON.stringify({ order: globalThis.order, count: globalThis.count, mod }));
    `
    : `
      globalThis.order = [];
      const mod = await import(${JSON.stringify(pathToFileURL(file).href)});
      process.stdout.write(JSON.stringify({ order: globalThis.order, count: globalThis.count, mod: { ...mod } }));
    `;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', code], { encoding: 'utf8' }),
  );
}

const e0 = runEntry('e0');
assert.deepStrictEqual(e0.order, ['x1', 'x0']);
assert.strictEqual(e0.count, 1);
assert.deepStrictEqual(e0.mod, { m2_v: 'm2', x0_v: 'x0' });

const e3 = runEntry('e3');
assert.deepStrictEqual(e3.order, ['x1', 'x0']);
assert.strictEqual(e3.count, 1);
assert.deepStrictEqual(e3.mod, { m1_v: 'm1', x0_v: 'x0' });
