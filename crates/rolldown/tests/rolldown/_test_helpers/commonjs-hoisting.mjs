import assert from 'node:assert';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

// Checks a case of the CommonJS hoisting corpus.
//
// - `wrappers`: the number of CommonJS modules that keep their wrapper. Each wrapper is one
//   `__commonJSMin(` call, so the number is the verdict of the case. The base config turns on
//   `onDemandWrapping.commonjs`, and the `extended-*` builds of the harness use it too. When the
//   option changes the output, the case also has the config variant `default`, which turns the
//   option off, and `wrappers` is `{ hoisting, default }`. See
//   internal-docs/commonjs-hoisting/implementation.md.
// - `stdout` and `error`: what node prints for the source when it runs it without a bundler. Each
//   build must do the same thing, whether a module hoists or keeps its wrapper.
// - `crossCheck`: why the bundle does not run against `stdout`. The value that the source prints
//   is bundler-specific, or rolldown does not implement the API.
// - `bug`: a known rolldown bug that makes the bundle print something else. The bundle must still
//   print something else, so a fix shows up as a failure that tells you to remove `bug`.
export function assertCorpusCase(testDir, { wrappers, stdout, error, crossCheck, bug }) {
  const dist = path.join(testDir, 'dist');
  const code = fs
    .readdirSync(dist)
    .filter((file) => file.endsWith('.js'))
    .map((file) => fs.readFileSync(path.join(dist, file), 'utf8'))
    .join('\n');
  const build = globalThis.__configName === 'default' ? 'default' : 'hoisting';
  const expected =
    typeof wrappers === 'number' && build === 'hoisting' ? wrappers : wrappers[build];
  assert.ok(Number.isInteger(expected), `\`wrappers\` has no value for the \`${build}\` build`);
  assert.strictEqual(
    code.split('__commonJSMin(').length - 1,
    expected,
    `the number of CommonJS modules that keep their wrapper in the \`${build}\` build`,
  );
  if (crossCheck) {
    return;
  }

  // The bundle is an ES module. Without this file, node runs a bundle with no `import` or `export`
  // as a CommonJS script in sloppy mode, where `this` is `globalThis` in a plain call.
  fs.writeFileSync(path.join(dist, 'package.json'), '{ "type": "module" }\n');
  const result = spawnSync(process.execPath, [path.join(dist, 'main.js')], { encoding: 'utf8' });
  if (bug) {
    assert.notStrictEqual(
      result.stdout,
      stdout,
      `the bundle prints what node prints, so remove \`bug\`: ${bug}`,
    );
    return;
  }
  assert.strictEqual(result.stdout, stdout);
  if (error) {
    assert.notStrictEqual(result.status, 0, 'the bundle must throw like the source');
    assert.match(result.stderr, new RegExp(error));
  } else {
    assert.strictEqual(result.status, 0, result.stderr);
  }
}
