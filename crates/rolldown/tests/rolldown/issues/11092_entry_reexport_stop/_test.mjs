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
      process.stdout.write(JSON.stringify({ order: globalThis.order, value: mod.value, fromC: mod.fromC, e0: mod.e0, got: mod.got }));
    `
    : `
      globalThis.order = [];
      const mod = await import(${JSON.stringify(pathToFileURL(file).href)});
      process.stdout.write(JSON.stringify({ order: globalThis.order, value: mod.value, fromC: mod.fromC, e0: mod.e0, got: mod.got }));
    `;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', code], { encoding: 'utf8' }),
  );
}

const a = runEntry('a');
assert.deepStrictEqual(a.order, ['ext2', 'ext0']);
assert.strictEqual(a.value, 7);
assert.strictEqual(a.fromC, 7);
assert.strictEqual(a.e0, 0);

const b = runEntry('b');
assert.deepStrictEqual(b.order, ['ext2', 'ext0']);

const bMixed = runEntry('b-mixed');
assert.deepStrictEqual(bMixed.order, ['ext2', 'ext0']);
assert.strictEqual(bMixed.got, 7);

const c = runEntry('c');
assert.deepStrictEqual(c.order, ['ext0']);
assert.strictEqual(c.fromC, 7);
assert.strictEqual(c.e0, 0);
