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
  // Large flat exports map exercising large-exports package resolution.
  const exports = Object.fromEntries(Array.from({ length: 40 }, (_, i) => [`./${i}`, './impl.js']));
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

test('package exports resolution respects the importing package above node_modules', async () => {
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

test('sibling files can have different tsconfig owners even after excluded lookups', async () => {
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
          expect((await this.resolve('pkg/0', excluded))?.id).toBe(path.join(target, 'impl.js'));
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

test('nested node_modules installations are not shadowed by root lookups and empty-array conditions stay blocked', async () => {
  const root = await realpath(await mkdtemp(path.join(tmpdir(), 'rolldown-nested-exports-')));
  onTestFinished(() => rm(root, { recursive: true, force: true }));
  const exportsMap: Record<string, unknown> = Object.fromEntries(
    Array.from({ length: 40 }, (_, i) => [`./${i}`, './impl.js']),
  );
  exportsMap['./blocked'] = { import: [], default: './impl.js' };

  for (const pkgRel of ['node_modules/pkg', 'nested/node_modules/pkg']) {
    const pkgDir = path.join(root, pkgRel);
    await mkdir(pkgDir, { recursive: true });
    await writeFile(
      path.join(pkgDir, 'package.json'),
      JSON.stringify({ name: 'pkg', type: 'module', exports: exportsMap }),
    );
    await writeFile(path.join(pkgDir, 'impl.js'), `export const loc = ${JSON.stringify(pkgRel)};`);
  }
  await mkdir(path.join(root, 'nested/src/k'), { recursive: true });
  const rootEntry = path.join(root, 'entry.js');
  const nestedA = path.join(root, 'nested/src/a.js');
  const nestedB = path.join(root, 'nested/src/k/b.js');
  await Promise.all([
    writeFile(rootEntry, 'export {};'),
    writeFile(nestedA, 'export {};'),
    writeFile(nestedB, 'export {};'),
  ]);

  const bundle = await rolldown({
    cwd: root,
    input: rootEntry,
    plugins: [
      {
        name: 'check-nested-and-blocked',
        async buildStart() {
          expect((await this.resolve('pkg/0', nestedA))?.id).toBe(
            path.join(root, 'nested/node_modules/pkg/impl.js'),
          );
          expect((await this.resolve('pkg/0', rootEntry))?.id).toBe(
            path.join(root, 'node_modules/pkg/impl.js'),
          );
          expect((await this.resolve('pkg/1', nestedB))?.id).toBe(
            path.join(root, 'nested/node_modules/pkg/impl.js'),
          );

          expect(await this.resolve('pkg/blocked', rootEntry)).toBeNull();
          expect((await this.resolve('pkg/0', rootEntry))?.id).toBe(
            path.join(root, 'node_modules/pkg/impl.js'),
          );
          expect(await this.resolve('pkg/blocked', rootEntry)).toBeNull();
        },
      },
    ],
  });
  onTestFinished(() => bundle.close());
  await bundle.generate({});
});

test('local package with large exports map does not shadow Node builtins on platform node', async () => {
  const root = await realpath(await mkdtemp(path.join(tmpdir(), 'rolldown-builtin-exports-')));
  onTestFinished(() => rm(root, { recursive: true, force: true }));
  const pkgDir = path.join(root, 'node_modules/fs');
  await mkdir(pkgDir, { recursive: true });
  const exportsMap = Object.fromEntries(
    ['promises', ...Array.from({ length: 35 }, (_, i) => String(i))].map((k) => [
      `./${k}`,
      './impl.js',
    ]),
  );
  const input = path.join(root, 'entry.js');
  await Promise.all([
    writeFile(input, 'export {};'),
    writeFile(path.join(pkgDir, 'impl.js'), 'export {};'),
    writeFile(
      path.join(pkgDir, 'package.json'),
      JSON.stringify({ name: 'fs', exports: exportsMap }),
    ),
  ]);

  const bundle = await rolldown({
    cwd: root,
    input,
    platform: 'node',
    plugins: [
      {
        name: 'check-builtins',
        async buildStart() {
          const first = await this.resolve('fs/promises', input);
          expect(first).toMatchObject({ id: 'fs/promises', external: true });
          const sub = await this.resolve('fs/0', input);
          expect(sub).toMatchObject({ id: path.join(pkgDir, 'impl.js'), external: false });
          const second = await this.resolve('fs/promises', input);
          expect(second).toMatchObject({ id: 'fs/promises', external: true });
        },
      },
    ],
  });
  onTestFinished(() => bundle.close());
  await bundle.generate({});
});
