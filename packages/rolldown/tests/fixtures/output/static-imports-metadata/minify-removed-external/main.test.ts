import { type OutputOptions, type Plugin, rolldown } from 'rolldown';
import { getOutputChunk } from 'rolldown-tests/utils';
import { expect, test } from 'vitest';

const dropConsole = { compress: { dropConsole: true } };
const nested = { entryFileNames: 'nested/[name].js' };

// `renderChunk` hooks run before minification.
const replace = (from: string, to: string): Plugin => ({
  name: 'replace',
  renderChunk: (code) => code.replaceAll(from, to),
});

const cases: {
  name: string;
  input: string;
  output: OutputOptions;
  plugins?: Plugin[];
  imports: string[];
}[] = [
  {
    name: 'drops an external whose only require() dropConsole removes',
    input: './console.cjs',
    output: { minify: dropConsole },
    imports: [],
  },
  {
    name: 'drops an external whose only require() is dead code',
    input: './dead-loop.cjs',
    output: { minify: true },
    imports: [],
  },
  {
    name: 'drops an external whose only require() a renderChunk hook made dead, with dce-only',
    input: './debug.cjs',
    output: { minify: 'dce-only' },
    plugins: [replace('DEBUG', 'false')],
    imports: [],
  },
  {
    name: 'drops an external whose import path differs from its file name',
    input: './relative.cjs',
    output: { minify: dropConsole, ...nested },
    imports: [],
  },
  {
    name: 'keeps an external whose require() stays',
    input: './console.cjs',
    output: { minify: true },
    imports: ['ext'],
  },
  {
    name: 'keeps an external whose require() stays at an import path that differs from its file name',
    input: './relative.cjs',
    output: { minify: true, ...nested },
    imports: ['ext-file.js'],
  },
  {
    name: 'keeps an external that another require() loads',
    input: './two-loads.cjs',
    output: { minify: dropConsole },
    imports: ['ext'],
  },
  {
    name: 'keeps an external that a top-level import loads',
    input: './top-level-import.js',
    output: { minify: dropConsole },
    imports: ['ext'],
  },
  {
    // In ESM output, the minifier merges the two calls into one call with a conditional argument.
    name: 'keeps the externals of require() calls that the minifier merges',
    input: './merged.cjs',
    output: { minify: true },
    imports: ['ext', 'ext-file.js'],
  },
  {
    // `chunk.imports` does not follow the edits of `renderChunk` hooks.
    name: 'keeps an external whose require() a renderChunk hook rewrote, as without minification',
    input: './exports.cjs',
    output: { minify: true },
    plugins: [replace('"ext"', '"other"')],
    imports: ['ext'],
  },
];

for (const format of ['es', 'cjs', 'iife', 'umd'] as const) {
  for (const { name, input, output, plugins, imports } of cases) {
    test(`${name} (${format})`, async () => {
      const bundle = await rolldown({
        input,
        cwd: import.meta.dirname,
        external: ['ext', /ext-file\.js$/],
        plugins,
      });

      try {
        const result = await bundle.generate({
          format,
          name: 'lib',
          globals: { ext: 'ext' },
          ...output,
        });
        expect(getOutputChunk(result).map((chunk) => chunk.imports)).toStrictEqual([imports]);
      } finally {
        await bundle.close();
      }
    });
  }
}

test('keeps external imports when compression merges require() calls', async () => {
  const bundle = await rolldown({
    input: './conditional.cjs',
    cwd: import.meta.dirname,
    platform: 'node',
    external: ['node:path', 'node:url', 'node:fs'],
  });

  try {
    const result = await bundle.generate({ format: 'es', minify: true });
    expect(getOutputChunk(result).map((chunk) => chunk.imports)).toStrictEqual([
      ['node:module', 'node:path', 'node:url', 'node:fs'],
    ]);
  } finally {
    await bundle.close();
  }
});
