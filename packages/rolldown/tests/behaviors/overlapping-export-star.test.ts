import { spawnSync } from 'node:child_process';
import { rolldown } from 'rolldown';
import { testsDir } from 'rolldown-tests/utils';
import { expect, test } from 'vitest';

// Package `i` re-exports the three packages below it, so the number of paths from the last
// package to the first grows exponentially, and a walk over every path does not finish. That
// would block this thread, so the build runs in a child process that can be killed.
test.for([
  ['no shared names', '', ''],
  [
    'a name that every other package exports',
    'if (i % 2) code += "export const version = 0;";',
    '',
  ],
  ['a name that only two packages export', 'if (i < 2) code += "export const version = 0;";', ''],
  ['a cycle through every package', '', 'export * from "p59";'],
])('overlapping `export *` barrels finish: %s', { timeout: 60_000 }, ([, extra, first]) => {
  const script = `
    import { rolldown } from 'rolldown';
    const load = (id) => {
      if (id === 'entry') return 'export * from "p59";';
      const i = Number(id.slice(1));
      let code = 'export const v' + i + ' = 0;';
      if (i === 0) code += ${JSON.stringify(first)};
      for (let dep = i - 1; dep >= Math.max(0, i - 3); dep--) code += 'export * from "p' + dep + '";';
      ${extra}
      return code;
    };
    const build = await rolldown({
      input: 'entry',
      onLog() {},
      plugins: [{ name: 'packages', resolveId: (id) => id, load }],
    });
    const { output } = await build.generate();
    console.log(output[0].exports.filter((name) => /^v\\d/.test(name)).length);
  `;
  const child = spawnSync(process.execPath, ['--input-type=module', '--eval', script], {
    cwd: testsDir(),
    encoding: 'utf8',
    timeout: 50_000,
  });
  expect(child.signal, 'the build did not finish').toBeNull();
  expect(child.status, child.stderr).toBe(0);
  expect(child.stdout.trim()).toBe('60');
});

test('a conflicting module is listed once, however many barrels lead to it', async () => {
  const modules: Record<string, string> = {
    entry: `export * from 'a'; export * from 'b'; export * from 'c';`,
    a: `export const name = 'a';`,
    b: `export * from 'shared';`,
    c: `export * from 'shared';`,
    shared: `export const name = 'shared';`,
  };
  const warnings: string[] = [];
  const build = await rolldown({
    input: 'entry',
    onLog(_level, log) {
      if (log.code === 'NAMESPACE_CONFLICT') warnings.push(log.message);
    },
    plugins: [{ name: 'modules', resolveId: (id) => id, load: (id) => modules[id] }],
  });
  await build.generate();
  expect(warnings).toHaveLength(1);
  expect(warnings[0]).toContain('re-exports "name" from one of the modules "a" and "shared" (');
});
