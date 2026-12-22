import { spawnSync } from 'node:child_process';
import { isWasiTest, testsDir } from 'rolldown-tests/utils';
import { expect, test } from 'vitest';

// Bundles the chain `m0`, `m1`, ... in a child process. `link` is a JS expression of `i`: the code
// with which `m${i}` reaches `m${i + 1}`.
function bundleChain(length: number, link: string) {
  const script = `
    import { rolldown } from 'rolldown';
    const length = ${length};
    const build = await rolldown({
      input: 'm0',
      plugins: [{
        name: 'chain',
        resolveId: (id) => id,
        load: (id) => {
          const i = Number(id.slice(1));
          const next = i + 1 < length ? ${link} : '';
          return next + 'export const v' + i + ' = 0;';
        },
      }],
    });
    await build.generate();
  `;
  const child = spawnSync(process.execPath, ['--input-type=module', '--eval', script], {
    cwd: testsDir(),
    encoding: 'utf8',
    timeout: 50_000,
    // A small stack makes a recursive walk overflow on a short chain.
    env: { ...process.env, RUST_MIN_STACK: String(1024 * 1024) },
  });
  expect(child.signal).toBeNull();
  expect(child.status, child.stderr).toBe(0);
}

test.skipIf(isWasiTest)(
  'a long `export *` chain does not overflow the stack',
  { timeout: 60_000 },
  () => {
    bundleChain(1200, `'export * from "m' + (i + 1) + '";'`);
  },
);

test.skipIf(isWasiTest)(
  'a long `import()` chain does not overflow the stack',
  { timeout: 60_000 },
  () => {
    // Every `import()` makes a dynamic entry. `m0` reads only `v1`, so tree shaking drops the other
    // links after the dynamic entries are sorted, and the output stays small.
    bundleChain(
      10_000,
      `i === 0 ? 'import("m1").then((m) => m.v1);' : 'export const lazy = () => import("m' + (i + 1) + '");'`,
    );
  },
);
