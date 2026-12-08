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
      process.stdout.write(JSON.stringify({ order: globalThis.order, keys: Object.keys(mod).sort() }));
    `
    : `
      globalThis.order = [];
      const mod = await import(${JSON.stringify(pathToFileURL(file).href)});
      process.stdout.write(JSON.stringify({ order: globalThis.order, keys: Object.keys(mod).sort() }));
    `;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', code], { encoding: 'utf8' }),
  );
}

const e0 = runEntry('e0');
assert.deepStrictEqual(e0.order, ['ext1', 'ext0']);
assert.deepStrictEqual(e0.keys, ['e0', 'e1', 'v2']);

const e2 = runEntry('e2');
assert.deepStrictEqual(e2.order, ['ext0']);
assert.deepStrictEqual(e2.keys, ['fromE2']);
