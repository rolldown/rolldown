import vm from 'node:vm';

import { originalPositionFor, TraceMap } from '@jridgewell/trace-mapping';
import { rolldown, RolldownMagicString } from 'rolldown';
import { expect, onTestFinished, test, vi } from 'vitest';
import { virtualPlugin } from '../src/inline-common-chunks/harness';
import { getOutputChunk } from '../src/utils';

test('renderBundle sees all rendered chunks, and composes edits before minification', async () => {
  const renderBundle = vi.fn();
  const build = await rolldown({
    input: './main.js',
    plugins: [
      virtualPlugin({
        './main.js': 'console.log("entry");\nexport const load = () => import("./dep.js");',
        './dep.js': 'export const value = "before edit";',
      }),
      {
        name: 'post-edit',
        renderBundle: {
          order: 'post',
          handler(_options, bundle) {
            const entry = Object.values(bundle).find((chunk) => chunk.isEntry)!;
            expect(entry.code).toContain('const added = "first edit";');
            return new Map([
              [
                entry.fileName,
                {
                  code: new RolldownMagicString(entry.code).prepend('\n\n'),
                },
              ],
            ]);
          },
        },
      },
      {
        name: 'render-edits',
        async renderChunk(code) {
          await Promise.resolve();
          return new RolldownMagicString(code).prepend('// rendered\n');
        },
        async renderBundle({ sourcemap }, bundle) {
          renderBundle();
          expect(sourcemap).toBe(true);
          expect(Object.keys(bundle)).toHaveLength(2);
          const entry = Object.values(bundle).find((chunk) => chunk.isEntry)!;
          const [dependency] = entry.dynamicImports;
          expect(dependency).toContain('!~{');
          expect(bundle[dependency].code).toContain('export');
          expect(bundle[dependency].code).toContain('// rendered');
          expect(entry.code).toContain('// rendered');
          const code = new RolldownMagicString(entry.code).prepend(
            'const added = "first edit";\nconsole.log(added);\n',
          );
          return new Map([
            [
              entry.fileName,
              {
                code: code.toString(),
                map: code.generateMap({ hires: 'boundary' }).toString(),
              },
            ],
          ]);
        },
      },
    ],
  });
  onTestFinished(() => build.close());

  const result = await build.generate({ minify: true, sourcemap: true });
  expect(renderBundle).toHaveBeenCalledTimes(1);
  const chunks = getOutputChunk(result);
  const entry = chunks.find((chunk) => chunk.isEntry)!;
  const dependency = chunks.find((chunk) => chunk.isDynamicEntry)!;
  expect(entry.code).toContain('first edit');
  expect(entry.code).not.toContain('const added');
  expect(entry.code).toContain(dependency.fileName);
  expect(dependency.code).toContain('before edit');

  const lines = entry.code.split('\n');
  const entryLog = /console\.log\(["'`]entry["'`]\)/;
  const logLine = lines.findIndex((line) => entryLog.test(line));
  expect(logLine).toBeGreaterThanOrEqual(0);
  const original = originalPositionFor(new TraceMap(entry.map!.toString()), {
    line: logLine + 1,
    column: lines[logLine].search(entryLog),
  });
  expect(original).toMatchObject({
    source: expect.stringMatching(/main\.js$/),
    line: 1,
    column: 0,
  });
});

test.each([true, 'dce-only', false] as const)(
  'renderBundle carries per-chunk source type edits through minify %s',
  async (minify) => {
    const build = await rolldown({
      input: ['./legacy.js', './modern.js'],
      plugins: [
        virtualPlugin({
          './legacy.js': 'globalThis.legacy = true;',
          './modern.js': 'export const url = import.meta.url;',
        }),
        {
          name: 'source-type-edit',
          renderChunk(code, chunk) {
            if (chunk.name === 'legacy') return { code, sourceType: 'commonjs' };
          },
          renderBundle(_options, bundle) {
            const legacy = Object.values(bundle).find((chunk) => chunk.name === 'legacy')!;
            expect(legacy.sourceType).toBe('commonjs');
            const code = new RolldownMagicString(legacy.code).prepend('var legacyGlobal = 42;\n');
            return new Map([[legacy.fileName, { code, sourceType: 'script' }]]);
          },
        },
        {
          name: 'source-type-observer',
          renderBundle(_options, bundle) {
            const legacy = Object.values(bundle).find((chunk) => chunk.name === 'legacy')!;
            expect(legacy.sourceType).toBe('script');
            return new Map([[legacy.fileName, { code: legacy.code }]]);
          },
          augmentChunkHash(chunk) {
            expect(chunk.sourceType).toBe(chunk.name === 'legacy' ? 'script' : 'module');
          },
        },
      ],
    });
    onTestFinished(() => build.close());

    const chunks = getOutputChunk(await build.generate({ format: 'es', minify }));
    const legacy = chunks.find((chunk) => chunk.name === 'legacy')!;
    const modern = chunks.find((chunk) => chunk.name === 'modern')!;
    const context = {};
    vm.runInNewContext(legacy.code, context);
    expect(context).toMatchObject({ legacyGlobal: 42, legacy: true });
    expect(modern.code).toContain('import.meta.url');
  },
);

test('renderBundle errors reach renderError with the plugin name', async () => {
  const onRenderError = vi.fn();
  const build = await rolldown({
    input: './main.js',
    plugins: [virtualPlugin({ './main.js': 'console.log("entry");' })],
  });
  onTestFinished(() => build.close());

  await expect(
    build.generate({
      plugins: [
        {
          name: 'invalid-edit',
          renderBundle() {
            return new Map([['missing.js', { code: '' }]]);
          },
          renderError: onRenderError,
        },
      ],
    }),
  ).rejects.toThrow(/invalid-edit[\s\S]*unknown chunk: missing\.js/);
  expect(onRenderError).toHaveBeenCalledTimes(1);
});

test('renderBundle uses the same chunk as the renderChunk graph for duplicate explicit names', async () => {
  let visibleModule: string | null = null;
  const build = await rolldown({
    plugins: [
      virtualPlugin({
        './first.js': 'console.log("first");',
        './second.js': 'console.log("second");',
      }),
      {
        name: 'duplicate-names',
        buildStart() {
          this.emitFile({ type: 'chunk', id: './first.js', fileName: 'same.js' });
          this.emitFile({ type: 'chunk', id: './second.js', fileName: 'same.js' });
        },
        renderChunk(_code, _chunk, _options, { chunks }) {
          visibleModule = chunks['same.js'].facadeModuleId;
        },
        renderBundle(_options, bundle) {
          expect(bundle['same.js'].facadeModuleId).toBe(visibleModule);
          return new Map([['same.js', { code: 'console.log("edited");' }]]);
        },
      },
    ],
  });
  onTestFinished(() => build.close());
  const chunks = getOutputChunk(await build.generate());
  expect(chunks).toHaveLength(2);
  expect(chunks.find((chunk) => chunk.facadeModuleId === visibleModule)?.code).toContain('edited');
  expect(chunks.find((chunk) => chunk.facadeModuleId !== visibleModule)?.code).not.toContain(
    'edited',
  );
});
