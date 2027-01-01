import vm from 'node:vm';

import { rolldown } from 'rolldown';
import { expect, test } from 'vitest';

import { virtualPlugin } from '../src/inline-common-chunks/harness';
import { getOutputChunk } from '../src/utils';

const systemScript = `
  var scriptGlobal = 42;
  System.register([], function () {
    "use strict";
    const obj = { '.a': 'red' };
    let out = '';
    return { execute() {
      Object.keys(obj).forEach(key => {
        if (typeof obj[key] !== 'object') {
          function appendStyle(cssKey) { out += cssKey; }
          appendStyle(key);
        }
      });
      globalThis.result = out;
    } };
  });
`;

test.each([true, 'dce-only'] as const)(
  'uses the source type of each chunk with minify %s',
  async (minify) => {
    const bundle = await rolldown({
      input: ['legacy.js', 'modern.js'],
      plugins: [
        virtualPlugin({
          'legacy.js': 'globalThis.legacy = true;',
          'modern.js': 'export const url = import.meta.url;',
        }),
        {
          name: 'to-systemjs',
          renderChunk(_code, chunk, _options, { magicString }) {
            expect(chunk.sourceType).toBe('module');
            if (chunk.name === 'legacy') {
              magicString!.prepend(systemScript);
              return { code: magicString!, sourceType: 'script' };
            }
          },
        },
        {
          name: 'return-code-without-source-type',
          renderChunk(code, chunk) {
            if (chunk.name === 'legacy') return { code, map: null };
          },
        },
        {
          name: 'check-source-type',
          renderChunk(_code, chunk, _options, { chunks }) {
            expect(chunk.sourceType).toBe(chunk.name === 'legacy' ? 'script' : 'module');
            expect(chunks[chunk.fileName]).not.toHaveProperty('sourceType');
          },
          augmentChunkHash(chunk) {
            expect(chunk.sourceType).toBe(chunk.name === 'legacy' ? 'script' : 'module');
          },
        },
      ],
    });
    try {
      const chunks = getOutputChunk(
        await bundle.generate({ format: 'es', minify, sourcemap: true }),
      );
      expect(chunks).toHaveLength(2);
      const legacy = chunks.find((chunk) => chunk.name === 'legacy')!;
      const modern = chunks.find((chunk) => chunk.name === 'modern')!;
      expect(legacy.code).toMatch(/['"]use strict['"]/);
      expect(legacy.map?.mappings).toBeTruthy();
      expect(modern.code).toContain('import.meta.url');
      const context = {
        System: {
          register(_deps: string[], register: () => { execute(): void }) {
            register().execute();
          },
        },
      };
      vm.runInNewContext(legacy.code, context);
      expect(context).toMatchObject({ scriptGlobal: 42, result: '.a', legacy: true });
    } finally {
      await bundle.close();
    }
  },
);

test('uses the last explicit source type for a chunk', async () => {
  const bundle = await rolldown({
    input: 'entry.js',
    plugins: [
      virtualPlugin({ 'entry.js': 'console.log("entry");' }),
      {
        name: 'to-script',
        renderChunk(code) {
          return { code, sourceType: 'script' };
        },
      },
      {
        name: 'to-commonjs',
        renderChunk(_code, chunk) {
          expect(chunk.sourceType).toBe('script');
          return { code: 'return 42;', sourceType: 'commonjs' };
        },
      },
    ],
  });
  try {
    const [chunk] = getOutputChunk(await bundle.generate({ format: 'es', minify: true }));
    expect(vm.compileFunction(chunk.code)()).toBe(42);
  } finally {
    await bundle.close();
  }
});

test('rejects import.meta when a hook declares script code', async () => {
  const bundle = await rolldown({
    input: 'entry.js',
    plugins: [
      virtualPlugin({ 'entry.js': 'console.log("entry");' }),
      {
        name: 'to-script',
        renderChunk() {
          return { code: 'console.log(import.meta.url);', sourceType: 'script' };
        },
      },
    ],
  });
  try {
    await expect(bundle.generate({ format: 'es', minify: true })).rejects.toThrow(/import\.meta/);
  } finally {
    await bundle.close();
  }
});
