import { resolve } from 'node:path';
import { originalPositionFor, TraceMap } from '@jridgewell/trace-mapping';
import { rolldown, RolldownMagicString } from 'rolldown';
import { code, include, withFilter } from 'rolldown/filter';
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

test('renderBundle filters current chunk code and passes the full bundle', async () => {
  const skipped = vi.fn();
  const matched = vi.fn();
  const build = await rolldown({
    input: './main.js',
    plugins: [
      virtualPlugin({
        './main.js': 'console.log("entry marker"); import("./dep.js");',
        './dep.js': 'console.log("dependency");',
      }),
      {
        name: 'add-marker',
        renderChunk(source, chunk) {
          if (chunk.isDynamicEntry) return `${source}\n// dependency marker`;
        },
        renderBundle: {
          filter: { code: { include: /marker/, exclude: 'entry marker' } },
          handler(_options, bundle) {
            expect(Object.keys(bundle)).toHaveLength(2);
            const entry = Object.values(bundle).find((chunk) => chunk.isEntry)!;
            return new Map([[entry.fileName, { code: `${entry.code}\n// edited marker` }]]);
          },
        },
      },
      withFilter(
        { name: 'match-edit', renderBundle: matched },
        { renderBundle: [include(code('edited marker'))] },
      ),
      {
        name: 'skip-call',
        renderBundle: {
          filter: { code: { include: 'entry marker', exclude: /marker/ } },
          handler: skipped,
        },
      },
    ],
  });
  onTestFinished(() => build.close());

  await build.generate();
  expect(matched).toHaveBeenCalledTimes(1);
  expect(skipped).not.toHaveBeenCalled();
});

test.each([
  { minify: false, secondEdit: false },
  { minify: true, secondEdit: false },
  { minify: false, secondEdit: true },
])(
  'renderBundle supplies the first sourcemap for a banner-only chunk with %j',
  async ({ minify, secondEdit }) => {
    // An absolute source avoids resolving relative to the WASI guest's working directory.
    const source = resolve(import.meta.dirname, 'rendered-input.js');
    const build = await rolldown({
      input: './empty.js',
      plugins: [
        virtualPlugin({ './empty.js': '' }),
        {
          name: 'map-banner',
          renderBundle(_options, bundle) {
            const [chunk] = Object.values(bundle);
            const code = new RolldownMagicString(chunk.code).prepend('\n');
            const map = code.generateMap({ source, hires: 'boundary' });
            return new Map([[chunk.fileName, { code: code.toString(), map: map.toString() }]]);
          },
        },
        {
          name: 'second-edit',
          renderBundle(_options, bundle) {
            if (!secondEdit) return;
            const [chunk] = Object.values(bundle);
            return new Map([
              [chunk.fileName, { code: new RolldownMagicString(chunk.code).prepend('\n') }],
            ]);
          },
        },
      ],
    });
    onTestFinished(() => build.close());

    const banner = 'console.log("banner");';
    const [chunk] = getOutputChunk(
      await build.generate({ dir: import.meta.dirname, minify, banner, sourcemap: true }),
    );
    const lines = chunk.code.split('\n');
    const logLine = lines.findIndex((line) => line.includes('console.log'));
    expect(logLine).toBeGreaterThanOrEqual(0);
    expect(chunk.map).not.toBeNull();
    const original = originalPositionFor(new TraceMap(chunk.map!.toString()), {
      line: logLine + 1,
      column: lines[logLine].indexOf('console.log'),
    });
    expect(original).toMatchObject({
      source: 'rendered-input.js',
      line: 1,
      column: 0,
    });

    const withoutSourcemap = await build.generate({ minify, banner, sourcemap: false });
    expect(getOutputChunk(withoutSourcemap)[0].map).toBeNull();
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
