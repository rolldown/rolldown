import { mkdtemp, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { rolldown } from 'rolldown';
import { viteTransformPlugin } from 'rolldown/experimental';
import { expect, onTestFinished, test } from 'vitest';

// https://github.com/rolldown/rolldown/issues/9598
test('watches the tsconfig of a file and the files it extends', async () => {
  const dir = await realpath(await mkdtemp(path.join(tmpdir(), 'vite-transform-')));
  onTestFinished(() => rm(dir, { recursive: true, force: true }));
  const files = {
    'main.ts': 'export const value: number = 1;',
    'tsconfig.json': JSON.stringify({ extends: './tsconfig.base.json' }),
    'tsconfig.base.json': '{}',
  };
  for (const [name, content] of Object.entries(files)) {
    await writeFile(path.join(dir, name), content);
  }

  const bundle = await rolldown({
    cwd: dir,
    input: './main.ts',
    // Only the plugin looks for a tsconfig.
    tsconfig: false,
    plugins: [viteTransformPlugin({ root: dir })],
  });
  await bundle.generate();
  const watchFiles = await bundle.watchFiles;
  await bundle.close();

  expect(watchFiles.sort()).toEqual(
    Object.keys(files)
      .map((name) => path.join(dir, name))
      .sort(),
  );
});
