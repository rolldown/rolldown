import { existsSync } from 'node:fs';
import { mkdtemp, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { build, rolldown } from 'rolldown';
import { expect, onTestFinished, test } from 'vitest';

test('a file created by a transform hook is visible for the rest of the scan', async () => {
  const root = await realpath(await mkdtemp(path.join(tmpdir(), 'rolldown-fs-transform-')));
  onTestFinished(() => rm(root, { recursive: true, force: true }));

  const entry = path.join(root, 'entry.js');
  const generated = path.join(root, 'generated.js');
  await writeFile(entry, 'export default "initial";\n');

  const bundle = await rolldown({
    input: entry,
    cwd: root,
    plugins: [
      {
        name: 'create-sibling-in-transform',
        async transform(_code, id) {
          if (id === entry) {
            await writeFile(generated, 'export default "generated-from-transform";\n');
            return 'export { default } from "./generated.js";\n';
          }
        },
      },
    ],
  });
  onTestFinished(() => bundle.close());

  const { output } = await bundle.generate({ format: 'esm' });
  expect(output[0].code).toContain('generated-from-transform');
});

test('resolves filenames that the host filesystem case-folds or normalizes', async () => {
  const root = await realpath(await mkdtemp(path.join(tmpdir(), 'rolldown-fs-unicode-')));
  onTestFinished(() => rm(root, { recursive: true, force: true }));

  const kelvinOnDisk = path.join(root, '\u212a.js');
  const asciiQuery = path.join(root, 'K.js');
  const entry = path.join(root, 'entry.js');

  await writeFile(kelvinOnDisk, 'export default "kelvin-ok";\n');
  await writeFile(entry, 'export { default } from "./K.js";\n');

  if (!existsSync(asciiQuery)) {
    // Case-sensitive filesystems (e.g. Linux ext4) do not fold U+212A to 'K'.
    return;
  }

  const bundle = await rolldown({
    input: entry,
    cwd: root,
  });
  onTestFinished(() => bundle.close());

  const { output } = await bundle.generate({ format: 'esm' });
  expect(output[0].code).toContain('kelvin-ok');
});

test('output hooks keep the resolver cache from the build phase', async () => {
  const root = await realpath(await mkdtemp(path.join(tmpdir(), 'rolldown-output-resolve-')));
  onTestFinished(() => rm(root, { recursive: true, force: true }));
  const entry = path.join(root, 'entry.js');
  const generated = path.join(root, 'generated.js');
  await writeFile(entry, 'export default 1;');

  let buildEndId: string | undefined;
  await build({
    input: entry,
    write: false,
    plugins: [
      {
        name: 'resolve-across-build-phases',
        async buildEnd() {
          expect(await this.resolve('./generated.js', entry)).toBeNull();
          await writeFile(generated, 'export default 2;');
          buildEndId = (await this.resolve('./generated.js', entry))?.id;
        },
        async generateBundle() {
          // Starting another build drains pending native drops before we probe the first resolver.
          await build({ input: generated, write: false });
          expect((await this.resolve('./generated.js', entry))?.id).toBe(buildEndId);
        },
      },
    ],
  });
});
