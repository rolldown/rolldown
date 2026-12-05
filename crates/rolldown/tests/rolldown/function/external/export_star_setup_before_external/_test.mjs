import assert from 'node:assert';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const dir = path.dirname(fileURLToPath(import.meta.url));

function runEntry(entryName) {
  const file = path.join(dir, 'dist', `${entryName}.js`);
  const code = `
    globalThis.order = [];
    const file = ${JSON.stringify(file)};
    const fs = await import('node:fs');
    const src = fs.readFileSync(file, 'utf8');
    if (src.includes('require(')) {
      const { createRequire } = await import('node:module');
      createRequire(file)(file);
    } else {
      const { pathToFileURL } = await import('node:url');
      await import(pathToFileURL(file).href);
    }
    process.stdout.write(JSON.stringify(globalThis.order));
  `;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', code], { encoding: 'utf8' }),
  );
}

assert.deepStrictEqual(runEntry('e0'), ['ext0', 'setup', 'ext1']);
assert.deepStrictEqual(runEntry('e1'), ['setup', 'ext1', 'ext0']);
