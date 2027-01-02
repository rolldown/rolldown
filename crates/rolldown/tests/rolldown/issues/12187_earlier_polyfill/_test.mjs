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
      globalThis.polyfilled = false;
      const { createRequire } = await import('node:module');
      const mod = createRequire(${JSON.stringify(file)})(${JSON.stringify(file)});
      process.stdout.write(JSON.stringify({ order: globalThis.order, keys: Object.keys(mod).sort() }));
    `
    : `
      globalThis.order = [];
      globalThis.polyfilled = false;
      const mod = await import(${JSON.stringify(pathToFileURL(file).href)});
      process.stdout.write(JSON.stringify({ order: globalThis.order, keys: Object.keys(mod).sort() }));
    `;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', code], { encoding: 'utf8' }),
  );
}

for (const entry of ['e1', 'e2']) {
  const res = runEntry(entry);
  assert.strictEqual(res.order[0], 'polyfill');
  assert.ok(
    res.order.includes('ext:polyfilled'),
    `expected ext to see polyfill, got ${JSON.stringify(res.order)}`,
  );
  assert.deepStrictEqual(res.keys, ['extVal']);
}
