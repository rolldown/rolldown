import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import nodePath from 'node:path';
import { rolldown } from 'rolldown';
import { viteImportGlobPlugin } from 'rolldown/experimental';
import { isWasiTest } from 'rolldown-tests/utils';
import { expect, test } from 'vitest';

// The validation mirrors vite's `import.meta.glob` argument checks
// (`packages/vite/src/node/__tests__/plugins/importGlob/parse.spec.ts`).

function virtualEntry(code: string) {
  return {
    name: 'virtual-entry',
    resolveId(id: string) {
      if (id === 'virtual:entry') return 'virtual:entry';
    },
    load(id: string) {
      if (id === 'virtual:entry') return code;
    },
  };
}

async function globError(code: string): Promise<unknown> {
  let error: unknown;
  try {
    const build = await rolldown({
      input: 'virtual:entry',
      plugins: [viteImportGlobPlugin(), virtualEntry(code)],
    });
    await build.generate({ format: 'esm' });
  } catch (e) {
    error = e;
  }
  expect(error, `expected \`${code}\` to fail the build`).toBeDefined();
  return error;
}

// vite reports these through the transform hook; the native plugin reports them
// through `transform` too, so the message must be found in the thrown error.
const errorCases: [code: string, expected: string][] = [
  // argument count
  ['import.meta.glob()', 'Invalid glob import syntax: Expected 1-2 arguments, but got 0'],
  [
    'import.meta.glob("./a.js", {}, {})',
    'Invalid glob import syntax: Expected 1-2 arguments, but got 3',
  ],
  // glob literals
  ['import.meta.glob(name)', 'Invalid glob import syntax: Could only use literals'],
  ['import.meta.glob([name])', 'Invalid glob import syntax: Could only use literals'],
  ['import.meta.glob([...globs])', 'Invalid glob import syntax: Could only use literals'],
  [
    'import.meta.glob(1)',
    'Invalid glob import syntax: Expected glob to be a string, but got "number"',
  ],
  [
    'import.meta.glob(true)',
    'Invalid glob import syntax: Expected glob to be a string, but got "boolean"',
  ],
  [
    'import.meta.glob(`./dir/${name}/*.js`)',
    'Invalid glob import syntax: Expected glob to be a string, but got dynamic template literal',
  ],
  // second argument
  [
    'import.meta.glob("./a.js", name)',
    'Invalid glob import syntax: Expected the second argument to be an object literal',
  ],
  [
    'import.meta.glob("./a.js", [])',
    'Invalid glob import syntax: Expected the second argument to be an object literal',
  ],
  // unknown option / not static
  // spellchecker:ignore-next-line
  ['import.meta.glob("./a.js", { inport: "setup" })', 'Unknown glob option "inport"'],
  [
    'import.meta.glob("./a.js", { eager: value })',
    'Vite is unable to parse the glob options as the value is not static',
  ],
  [
    'import.meta.glob("./a.js", { ...options })',
    'Vite is unable to parse the glob options as the value is not static',
  ],
  // option types
  [
    'import.meta.glob("./a.js", { eager: 123 })',
    'Expected glob option "eager" to be of type boolean, but got number',
  ],
  [
    'import.meta.glob("./a.js", { eager: "true" })',
    'Expected glob option "eager" to be of type boolean, but got string',
  ],
  [
    'import.meta.glob("./a.js", { import: 1 })',
    'Expected glob option "import" to be of type string, but got number',
  ],
  [
    'import.meta.glob("./a.js", { query: 123 })',
    'Expected glob option "query" to be of type object or string, but got number',
  ],
  [
    'import.meta.glob("./a.js", { query: { foo: {} } })',
    'Expected glob option "query.foo" to be of type string, number, or boolean, but got object',
  ],
  [
    'import.meta.glob("./a.js", { query: { foo: null } })',
    'Expected glob option "query.foo" to be of type string, number, or boolean, but got object',
  ],
  [
    'import.meta.glob("./a.js", { phase: "source" })',
    'Expected glob option "phase" to be "defer" or "evaluation", but got "source"',
  ],
  // base
  [
    'import.meta.glob("./a.js", { base: "foo" })',
    "Option \"base\" must start with '/', './' or '../', but got \"foo\"",
  ],
  ['import.meta.glob("./a.js", { base: "!/foo" })', 'Option "base" cannot start with "!"'],
  // as
  [
    'import.meta.glob("./a.js", { as: "raw", query: "hi" })',
    'Options "as" and "query" cannot be used together',
  ],
  [
    'import.meta.glob("./a.js", { as: "raw", import: "setup" })',
    'Option "import" can only be "default" or "*" when "as" is "raw", but got "setup"',
  ],
  // virtual modules
  ['import.meta.glob("./a.js")', "In virtual modules, all globs must start with '/'"],
];

test.each(errorCases)('errors on `%s`', async (code, expected) => {
  expect(String(await globError(code))).toContain(expected);
});

test('an error points at the wrong option', async () => {
  const code = 'const a = 1;\nimport.meta.glob("/*.js", { import: "a", eager: a });';
  expect(await globError(code)).toMatchObject({
    errors: [{ id: 'virtual:entry', pos: code.indexOf('eager'), loc: { line: 2, column: 41 } }],
  });
});

async function transformGlob(args: string): Promise<string> {
  let transformed = '';
  const build = await rolldown({
    input: 'virtual:entry.ts',
    plugins: [
      {
        name: 'virtual-entry',
        resolveId: (id) => id,
        load: () => `import.meta.glob(${args});`,
      },
      viteImportGlobPlugin({
        root: nodePath.join(import.meta.dirname, '../fixtures/builtin-plugin/import-glob/query'),
      }),
      {
        name: 'read-transformed',
        transform(code, id) {
          if (id !== 'virtual:entry.ts') return;
          transformed = code;
          return '';
        },
      },
    ],
  });
  await build.generate({ format: 'esm' });
  expect(transformed).toContain('/dir/');
  return transformed;
}

const staticCases: [args: string, same: string][] = [
  // minified booleans
  ['"/dir/*.js", { eager: !0 }', '"/dir/*.js", { eager: true }'],
  ['"/dir/*.js", { eager: !1 }', '"/dir/*.js", { eager: false }'],
  ['"/dir/*.js", { query: { a: -1 } }', '"/dir/*.js", { query: "?a=-1" }'],
  // tsdown runs the plugin on TypeScript source
  ['["/dir/*.js" as string] as const', '"/dir/*.js"'],
  ['"/dir/*.js", { eager: true } as const', '"/dir/*.js", { eager: true }'],
];

test.each(staticCases)('`%s` is the same as `%s`', async (args, same) => {
  expect(await transformGlob(args)).toBe(await transformGlob(same));
});

// Unlike vite, a glob that does not resolve to an absolute path is a warning, not
// an error: the build keeps the call as-is. #6106 chose this on purpose so tsdown
// builds (which enable the plugin by default) don't fail on such libraries.
test('unresolvable glob warns and keeps the call untransformed', async () => {
  const warnings: string[] = [];
  const build = await rolldown({
    input: 'virtual:entry',
    onLog(level, log) {
      if (level === 'warn') warnings.push(log.message);
    },
    plugins: [
      viteImportGlobPlugin(),
      virtualEntry(`export const m = import.meta.glob("$missing/*.js");\n`),
    ],
  });
  const { output } = await build.generate({ format: 'esm' });
  expect(output[0].code).toContain('import.meta.glob("$missing/*.js")');
  expect(warnings).toEqual([expect.stringContaining('Invalid glob pattern')]);
});

// The deprecated `as` option still works, converted to `query` with a warning,
// like vite's `parseGlobOptions`. The loader marks a module reached with `?raw`,
// so `isRaw` in the output proves the `as` -> `query` conversion happened.
const asCases: [options: string, expected: string[]][] = [
  // `as: 'raw'` implies `import: 'default'`, so the lazy import picks `m.default`.
  ['{ as: "raw" }', ['isRaw', '.then((m) => m']],
  // `import: '*'` stays an eager namespace import.
  ['{ as: "raw", import: "*", eager: true }', ['isRaw']],
];

test.skipIf(isWasiTest).each(asCases)(
  '`as` option is converted to `query`: %s',
  async (options, expected) => {
    const root = await mkdtemp(nodePath.join(tmpdir(), 'rolldown-import-glob-as-'));
    try {
      await writeFile(nodePath.join(root, 'a.js'), 'export default 1;\n');
      const warnings: string[] = [];
      const build = await rolldown({
        input: 'virtual:entry',
        onLog(level, log) {
          if (level === 'warn') warnings.push(log.message);
        },
        plugins: [
          viteImportGlobPlugin({ root }),
          virtualEntry(`export const modules = import.meta.glob('/*.js', ${options});\n`),
          {
            name: 'root-files',
            resolveId(id: string) {
              const [file] = id.split('?');
              if (file.startsWith('/')) return id.replace(file, nodePath.join(root, file.slice(1)));
            },
            load(id: string) {
              if (id.includes('?raw')) {
                return 'export const isRaw = true;\nexport default isRaw;\n';
              }
            },
          },
        ],
      });
      const { output } = await build.generate({ format: 'esm' });
      const code = output.map((chunk) => ('code' in chunk ? chunk.code : '')).join('\n');
      for (const part of expected) {
        expect(code).toContain(part);
      }
      expect(warnings).toEqual([
        expect.stringContaining('The glob option "as" has been deprecated in favour of "query"'),
      ]);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  },
);
