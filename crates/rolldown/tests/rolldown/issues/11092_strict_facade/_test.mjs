import assert from 'node:assert';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const dir = path.dirname(fileURLToPath(import.meta.url));

function runEntry(entryName) {
  const url = pathToFileURL(path.join(dir, 'dist', `${entryName}.js`)).href;
  const code = `
    globalThis.order = [];
    await import(${JSON.stringify(url)});
    process.stdout.write(JSON.stringify(globalThis.order));
  `;
  return JSON.parse(
    execFileSync(process.execPath, ['--input-type=module', '-e', code], { encoding: 'utf8' }),
  );
}

assert.deepStrictEqual(runEntry('e0'), ['ext1', 'ext0']);
assert.deepStrictEqual(runEntry('e1'), ['ext1', 'ext0']);
assert.deepStrictEqual(runEntry('e2'), ['ext0']);
