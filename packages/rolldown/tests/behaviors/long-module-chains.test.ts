import { spawnSync } from 'node:child_process';
import { isWasiTest, testsDir } from 'rolldown-tests/utils';
import { expect, test } from 'vitest';

test.skipIf(isWasiTest)(
  'a long `export *` chain does not overflow the stack',
  { timeout: 60_000 },
  () => {
    const script = `
      import { rolldown } from 'rolldown';
      const length = 1200;
      const build = await rolldown({
        input: 'm0',
        plugins: [{
          name: 'chain',
          resolveId: (id) => id,
          load: (id) => {
            const i = Number(id.slice(1));
            const next = i + 1 < length ? 'export * from "m' + (i + 1) + '";' : '';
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
  },
);
