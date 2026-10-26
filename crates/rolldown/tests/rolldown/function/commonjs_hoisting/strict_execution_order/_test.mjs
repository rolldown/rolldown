import assert from 'node:assert';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const dist = path.join(import.meta.dirname, 'dist');
const code = fs
  .readdirSync(dist)
  .filter((file) => file.endsWith('.js'))
  .map((file) => fs.readFileSync(path.join(dist, file), 'utf8'))
  .join('\n');
assert.ok(!code.includes('__commonJSMin('), 'mod.cjs must hoist');

// Each entry runs in its own process, so each one evaluates the shared code one time.
function run(entry) {
  const url = new URL(`./dist/${entry}.js`, import.meta.url).href;
  const script = `globalThis.order = []; await import(${JSON.stringify(url)}); console.log(JSON.stringify(globalThis.order));`;
  const result = spawnSync(process.execPath, ['--input-type=module', '--eval', script], {
    encoding: 'utf8',
  });
  assert.strictEqual(result.status, 0, result.stderr);
  return JSON.parse(result.stdout);
}

// The order that node gives for the source.
assert.deepStrictEqual(run('entry-a'), ['side', 'mod', 'a:x']);
assert.deepStrictEqual(run('entry-b'), ['mod', 'side', 'b:x']);
