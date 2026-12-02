import { mkdir, mkdtemp, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { rolldown } from 'rolldown';
import { expect, onTestFinished, test } from 'vitest';

async function project(rootManifest = {}, targetFields = {}) {
  const root = await realpath(await mkdtemp(path.join(tmpdir(), 'rolldown-package-exports-')));
  onTestFinished(() => rm(root, { recursive: true, force: true }));
  const target = path.join(root, 'app/node_modules/pkg');
  const plain = path.join(root, 'app/plain');
  await mkdir(target, { recursive: true });
  await mkdir(plain);
  // This size exercises the indexed exports path.
  const exports = Object.fromEntries(Array.from({ length: 32 }, (_, i) => [`./${i}`, './impl.js']));
  await Promise.all([
    writeFile(path.join(root, 'package.json'), JSON.stringify(rootManifest)),
    writeFile(path.join(plain, 'package.json'), '{}'),
    writeFile(path.join(plain, 'entry.js'), 'export {};'),
    writeFile(path.join(root, 'app/entry.js'), 'export {};'),
    writeFile(path.join(root, 'shim.js'), 'export {};'),
    writeFile(
      path.join(target, 'package.json'),
      JSON.stringify({ name: 'pkg', exports, ...targetFields }),
    ),
    writeFile(path.join(target, 'impl.js'), 'export {};'),
    writeFile(path.join(target, 'shim.js'), 'export {};'),
  ]);
  return { root, target, plain };
}

test('a warmed exports table respects the importing package above node_modules', async () => {
  const { root, target, plain } = await project({
    browser: { 'pkg/1': './shim.js' },
    imports: { '#internal': './shim.js' },
  });
  const input = path.join(root, 'app/entry.js');
  const bundle = await rolldown({
    input,
    platform: 'browser',
    plugins: [
      {
        name: 'check-resolution',
        async buildStart() {
          expect((await this.resolve('pkg/0', path.join(plain, 'entry.js')))?.id).toBe(
            path.join(target, 'impl.js'),
          );
          expect((await this.resolve('pkg/0', input))?.id).toBe(path.join(target, 'impl.js'));
          expect((await this.resolve('pkg/1', input))?.id).toBe(path.join(root, 'shim.js'));
          expect((await this.resolve('#internal', input))?.id).toBe(path.join(root, 'shim.js'));
        },
      },
    ],
  });
  onTestFinished(() => bundle.close());
  await bundle.generate({});
});

test('custom nested alias fields apply to package exports targets', async () => {
  const { root, target } = await project({}, { custom: { aliases: { './impl.js': './shim.js' } } });
  const input = path.join(root, 'app/entry.js');
  const bundle = await rolldown({
    input,
    resolve: { aliasFields: [['custom', 'aliases']] },
    plugins: [
      {
        name: 'check-resolution',
        async buildStart() {
          for (const id of ['pkg/0', 'pkg/1']) {
            expect((await this.resolve(id, input))?.id).toBe(path.join(target, 'shim.js'));
          }
        },
      },
    ],
  });
  onTestFinished(() => bundle.close());
  await bundle.generate({});
});

test('sibling files can have different tsconfig owners for resolution and JSX', async () => {
  const { root, target } = await project();
  const dir = path.join(root, 'app');
  const excluded = path.join(dir, 'excluded.ts');
  const included = path.join(dir, 'included.tsx');
  await Promise.all([
    writeFile(excluded, 'export { default } from "./included.tsx";'),
    writeFile(included, 'export default <div />;'),
    writeFile(
      path.join(dir, 'tsconfig.json'),
      JSON.stringify({
        files: ['included.tsx'],
        compilerOptions: {
          jsx: 'react',
          jsxFactory: 'includedFactory',
          paths: { 'pkg/1': ['../shim.js'] },
        },
      }),
    ),
  ]);
  const bundle = await rolldown({
    input: excluded,
    tsconfig: true,
    plugins: [
      {
        name: 'check-resolution',
        async buildStart() {
          expect((await this.resolve('pkg/1', excluded))?.id).toBe(path.join(target, 'impl.js'));
          expect((await this.resolve('pkg/1', included))?.id).toBe(path.join(root, 'shim.js'));
        },
      },
    ],
  });
  onTestFinished(() => bundle.close());
  const { output } = await bundle.generate({});
  expect(output[0].code).toContain('includedFactory(');
});
