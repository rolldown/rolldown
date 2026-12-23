import { execFileSync } from 'node:child_process';
import { join, resolve } from 'node:path';
import type { OutputChunk, OutputOptions, Plugin, RolldownOutput } from 'rolldown';
import { rolldown } from 'rolldown';
import { describe, expect, onTestFinished, test } from 'vitest';
import { virtualPlugin } from '../src/inline-common-chunks/harness';
import { getOutputAsset, getOutputChunk } from '../src/utils';

const documentUrl = 'https://example.com/';
const input = { e1: './e1.js', e2: './e2.js', e3: './e3.js' };
const expectedLogs = {
  e1: ['e1 A:tinyLR C:tinyLR only-C'],
  e2: ['e2 A:tinyLR B:tinyLR'],
  e3: ['e3 B:tinyLR C:tinyLR'],
};

function fixture({ codeEdit = false, reverseMembers = false, copiedMember = false } = {}) {
  const modules: Record<string, string> = {
    './e1.js': `import { fromA } from './a/shared.js'; import { fromC, onlyInC } from './c/shared.js'; globalThis.log('e1 ' + fromA() + ' ' + fromC() + ' ' + onlyInC());`,
    './e2.js': `import { fromA } from './a/shared.js'; import { fromB } from './b/shared.js'; globalThis.log('e2 ' + fromA() + ' ' + fromB());`,
    './e3.js': `import { fromB } from './b/shared.js'; import { fromC } from './c/shared.js'; globalThis.log('e3 ' + fromB() + ' ' + fromC());`,
    './0/tiny.js': copiedMember
      ? `import { suffix } from './0/extra.js'; export const tiny = () => 'tiny' + suffix;`
      : `export const tiny = () => 'tiny';`,
    './0/extra.js': `export const suffix = String(globalThis.suffix ?? '!');`,
  };
  for (const letter of ['a', 'b', 'c']) {
    const imports = [
      `import { left } from './${letter}/left.js';`,
      `import { right } from './${letter}/right.js';`,
    ];
    if (reverseMembers) imports.reverse();
    const label = letter === 'a' && codeEdit ? 'A2' : letter.toUpperCase();
    modules[`./${letter}/shared.js`] = `
      import { tiny } from './0/tiny.js';
      ${imports.join('\n')}
      export const from${letter.toUpperCase()} = () => '${label}:' + tiny() + left + right;
      ${letter === 'c' ? `export const onlyInC = () => 'only-C';` : ''}
    `;
    modules[`./${letter}/left.js`] = `export const left = String(globalThis.left ?? 'L');`;
    modules[`./${letter}/right.js`] = `export const right = String(globalThis.right ?? 'R');`;
  }
  return modules;
}

function options(inline: boolean, extra: OutputOptions = {}): OutputOptions {
  return {
    format: 'esm',
    strictExecutionOrder: true,
    entryFileNames: '[name].js',
    chunkFileNames: 'shared-[hash].js',
    codeSplitting: inline ? { inlineChunks: { maxSize: Infinity, exclude: /\/[abc]\// } } : {},
    ...extra,
  };
}

async function build(inline: boolean, modules = fixture(), outputOptions: OutputOptions = {}) {
  const bundle = await rolldown({
    input,
    preserveEntrySignatures: false,
    experimental: { chunkImportMap: true },
    plugins: [virtualPlugin(modules)],
  });
  try {
    return await bundle.generate(options(inline, outputOptions));
  } finally {
    await bundle.close();
  }
}

function importMap(output: RolldownOutput): Record<string, string> {
  const asset = getOutputAsset(output).find((asset) => asset.fileName === 'importmap.json')!;
  return JSON.parse(String(asset.source)).imports;
}

function alias(output: RolldownOutput, chunk: OutputChunk): string {
  const target = new URL(chunk.fileName, documentUrl).href;
  const match = Object.entries(importMap(output)).find(
    ([, filename]) => new URL(filename, documentUrl).href === target,
  );
  expect(match, chunk.fileName).toBeDefined();
  return match![0];
}

function carrierAliases(output: RolldownOutput) {
  return ['a', 'b', 'c'].map((letter) => {
    const chunk = getOutputChunk(output).find((chunk) =>
      chunk.moduleIds.includes(`./${letter}/shared.js`),
    )!;
    return alias(output, chunk);
  });
}

function execute(output: RolldownOutput, entryName: string): string[] {
  const chunks = getOutputChunk(output);
  const entry = chunks.find((chunk) => chunk.isEntry && chunk.name === entryName)!;
  const result = execFileSync(
    process.execPath,
    [
      '--experimental-vm-modules',
      '--input-type=module',
      '-e',
      `
        import { readFileSync } from 'node:fs';
        import { createContext, SourceTextModule } from 'node:vm';
        const { chunks, imports, entry } = JSON.parse(readFileSync(0, 'utf8'));
        const documentUrl = ${JSON.stringify(documentUrl)};
        const logs = [];
        const context = createContext({ log: (value) => logs.push(value) });
        const mappings = new Map(Object.entries(imports).map(([key, value]) => [
          new URL(key, documentUrl).href, new URL(value, documentUrl).href,
        ]));
        const modules = new Map(chunks.map(chunk => {
          const identifier = new URL(chunk.fileName, documentUrl).href;
          return [identifier, new SourceTextModule(chunk.code, { context, identifier })];
        }));
        const root = modules.get(new URL(entry, documentUrl).href);
        await root.link((specifier, parent) => {
          const address = new URL(specifier, parent.identifier).href;
          const target = mappings.get(address) ?? address;
          if (!modules.has(target)) throw new Error('Missing import-map target: ' + target);
          return modules.get(target);
        });
        await root.evaluate();
        process.stdout.write(JSON.stringify(logs));
      `,
    ],
    {
      input: JSON.stringify({ chunks, imports: importMap(output), entry: entry.fileName }),
      encoding: 'utf8',
      stdio: ['pipe', 'pipe', 'pipe'],
    },
  );
  return JSON.parse(result);
}

function chunk(output: RolldownOutput, name: string): OutputChunk {
  return getOutputChunk(output).find((chunk) => chunk.name === name)!;
}

function renamed(a: RolldownOutput, b: RolldownOutput): string[] {
  return getOutputChunk(a)
    .map((chunk) => chunk.name)
    .filter((name) => chunk(a, name).fileName !== chunk(b, name).fileName)
    .sort();
}

describe('chunkImportMap', () => {
  test('rewrites imports in every chunk with the same explicit file name', async () => {
    const build = await rolldown({
      experimental: { chunkImportMap: true },
      plugins: [
        virtualPlugin({
          './first.js': 'export const load = () => import("./dep.js");',
          './second.js': 'export const load = () => import("./dep.js");',
          './dep.js': 'export const value = "dependency";',
        }),
        {
          name: 'duplicate-names',
          buildStart() {
            this.emitFile({ type: 'chunk', id: './first.js', fileName: 'same.js' });
            this.emitFile({ type: 'chunk', id: './second.js', fileName: 'same.js' });
          },
        },
      ],
    });
    onTestFinished(() => build.close());

    const output = await build.generate();
    const chunks = getOutputChunk(output);
    const dependency = chunks.find((chunk) => chunk.isDynamicEntry)!;
    const dependencyAlias = alias(output, dependency);
    expect(dependencyAlias).not.toBe(`/${dependency.fileName}`);
    const entries = chunks.filter((chunk) => chunk.fileName === 'same.js');
    expect(entries).toHaveLength(2);
    for (const entry of entries) {
      expect(entry.code).toContain(`import(".${dependencyAlias}")`);
    }
  });

  test.each([false, true].flatMap((inline) => [false, true].map((minify) => ({ inline, minify }))))(
    'same-named common chunks resolve to their own code: %j',
    async ({ inline, minify }) => {
      const output = await build(inline, fixture(), { minify });
      const chunks = getOutputChunk(output);
      const imports = importMap(output);
      expect(Object.keys(imports)).toHaveLength(chunks.filter((chunk) => !chunk.isEntry).length);
      const keys = Object.keys(imports).map((key) => new URL(key, documentUrl).href);
      expect(new Set(keys).size).toBe(keys.length);
      expect(new Set(carrierAliases(output)).size).toBe(3);
      for (const [name, logs] of Object.entries(expectedLogs)) {
        expect(execute(output, name)).toEqual(logs);
      }
      for (const letter of ['a', 'b', 'c']) {
        const chunk = chunks.find((chunk) => chunk.moduleIds.includes(`./${letter}/shared.js`))!;
        expect(chunk.moduleIds.includes('./0/tiny.js')).toBe(inline);
        expect('./0/tiny.js' in chunk.modules).toBe(inline);
      }
    },
  );

  test.each([false, true])(
    'logical-member aliases survive unrelated edits, inline=%s',
    async (inline) => {
      const baseline = carrierAliases(await build(inline));
      for (const variant of [
        { codeEdit: true },
        { reverseMembers: true },
        { copiedMember: true },
      ]) {
        expect(
          carrierAliases(await build(inline, fixture(variant))),
          JSON.stringify(variant),
        ).toEqual(baseline);
      }
    },
  );

  test('entry aliases use facade identity in both inlining modes', async () => {
    const aliases = [];
    for (const inline of [false, true]) {
      const output = await build(inline, fixture(), { entryFileNames: '[name]-[hash].js' });
      aliases.push(
        Object.keys(input).map((name) =>
          alias(
            output,
            getOutputChunk(output).find((chunk) => chunk.isEntry && chunk.name === name)!,
          ),
        ),
      );
      for (const [name, logs] of Object.entries(expectedLogs)) {
        expect(execute(output, name)).toEqual(logs);
      }
    }
    expect(aliases[1]).toEqual(aliases[0]);
  });
  test('aliases do not depend on the folder the build runs from', async () => {
    const build = async (cwd: string) => {
      const files = Object.fromEntries(
        Object.entries(fixture()).map(([id, code]) => [join(cwd, id), code]),
      );
      const plugin: Plugin = {
        name: 'folder',
        resolveId: (id) => (join(cwd, id) in files ? join(cwd, id) : undefined),
        load: (id) => files[id],
      };
      const bundle = await rolldown({
        input,
        cwd,
        preserveEntrySignatures: false,
        experimental: { chunkImportMap: true },
        plugins: [plugin],
      });
      onTestFinished(() => bundle.close());
      return bundle.generate(options(false, { entryFileNames: '[name]-[hash].js' }));
    };
    const fileNames = (output: RolldownOutput) =>
      getOutputChunk(output)
        .map((chunk) => chunk.fileName)
        .sort();
    const a = await build(resolve('/project-a'));
    const b = await build(resolve('/nested/project-b'));
    expect(Object.keys(importMap(a))).toHaveLength(getOutputChunk(a).length);
    expect(importMap(b)).toEqual(importMap(a));
    expect(fileNames(b)).toEqual(fileNames(a));
  });

  test.each(['entry', 'common'])(
    'path and non-path module IDs have distinct %s aliases',
    async (kind) => {
      const cwd = resolve('/project');
      const members = ['a/shared.js', 'b/shared.js'].flatMap((id) => [id, join(cwd, id)]);
      const entries = members.map((_, index) => join(cwd, `e${index}.js`));
      const files: Record<string, string> = {};
      for (const [index, id] of members.entries()) {
        files[id] = `export const value = () => '${index}';`;
        files[entries[index]] = `
          import { value as left } from ${JSON.stringify(id)};
          import { value as right } from ${JSON.stringify(members[(index + 1) % members.length])};
          globalThis.log(left() + right());
        `;
      }
      const bundle = await rolldown({
        cwd,
        input: kind === 'entry' ? [...entries, ...members] : entries,
        preserveEntrySignatures: false,
        experimental: { chunkImportMap: true },
        plugins: [virtualPlugin(files)],
      });
      onTestFinished(() => bundle.close());
      const output = await bundle.generate(options(false, { entryFileNames: '[name]-[hash].js' }));
      expect(Object.keys(importMap(output))).toHaveLength(getOutputChunk(output).length);
      for (let index = 0; index < members.length; index++) {
        expect(execute(output, `e${index}`)).toEqual([`${index}${(index + 1) % members.length}`]);
      }
    },
  );
});

describe('chunkImportMap.include', () => {
  type Include = string | RegExp | (string | RegExp)[];

  // `main` imports `editor` dynamically. `editor` imports `common`, which imports `vendor`.
  function modules({ vendor = 'V', common = 'C' } = {}) {
    return {
      './main.js': `globalThis.open = () => import('./editor.js');`,
      './editor.js': `import { common } from './common.js'; export const editor = () => common();`,
      './common.js': `import { vendor } from './vendor.js'; export const common = () => vendor() + '${common}';`,
      './vendor.js': `export const vendor = () => '${vendor}';`,
    };
  }

  async function build(files: Record<string, string>, include: Include, plugins: Plugin[] = []) {
    const bundle = await rolldown({
      input: { main: './main.js' },
      experimental: { chunkImportMap: { include } },
      plugins: [virtualPlugin(files), ...plugins],
    });
    onTestFinished(() => bundle.close());
    return bundle.generate({
      entryFileNames: '[name]-[hash].js',
      chunkFileNames: '[name]-[hash].js',
      codeSplitting: {
        includeDependenciesRecursively: false,
        groups: ['common', 'vendor'].map((name) => ({ name, test: new RegExp(name) })),
      },
    });
  }

  const stableName = (output: RolldownOutput, name: string) =>
    alias(output, chunk(output, name)).slice(1);

  test.each<[string, Include]>([
    ['a string', 'common'],
    ['a regex', /^comm/],
    // a string has to equal the chunk name, so `edit` does not match `editor`
    ['an array', ['edit', /^common$/]],
  ])('maps only the chunks matched by %s', async (_, include) => {
    const output = await build(modules(), include);
    expect(Object.values(importMap(output))).toEqual([`/${chunk(output, 'common').fileName}`]);
    expect(chunk(output, 'editor').code).toContain(`"./${stableName(output, 'common')}"`);
    expect(chunk(output, 'common').code).toContain(`"./${chunk(output, 'vendor').fileName}"`);
  });

  test('a chunk is renamed only when its content changes', async () => {
    const base = await build(modules(), 'common');
    expect(renamed(base, await build(modules({ common: 'C2' }), 'common'))).toEqual(['common']);
    // `editor` only holds the stable name of `common`, so `editor` and `main` keep their names.
    expect(renamed(base, await build(modules({ vendor: 'V2' }), 'common'))).toEqual([
      'common',
      'vendor',
    ]);
  });

  // Vite lists the files that a dynamic import loads in the importer this way.
  test.each(['renderChunk', 'renderBundle'] as const)(
    'a file name written in `%s` is covered by the hash',
    async (hook) => {
      const listChunks: Plugin = { name: 'list-chunks' };
      const listFiles = (code: string, fileName: string, chunks: object) => {
        const files = Object.keys(chunks).filter((file) => file !== fileName);
        return { code: `${code}\nglobalThis.files = ${JSON.stringify(files)};`, map: null };
      };
      if (hook === 'renderChunk') {
        listChunks.renderChunk = (code, chunk, _options, { chunks }) => {
          if (chunk.name === 'main') return listFiles(code, chunk.fileName, chunks);
        };
      } else {
        listChunks.renderBundle = (_options, bundle) => {
          const main = Object.values(bundle).find((chunk) => chunk.name === 'main')!;
          return new Map([[main.fileName, listFiles(main.code, main.fileName, bundle)]]);
        };
      }
      const base = await build(modules(), 'common', [listChunks]);
      const main = chunk(base, 'main').code;
      expect(main).toContain(`"${stableName(base, 'common')}"`);
      expect(main).toContain(`"${chunk(base, 'vendor').fileName}"`);

      const edit = async (edit: Parameters<typeof modules>[0]) =>
        renamed(base, await build(modules(edit), 'common', [listChunks]));
      expect(await edit({ common: 'C2' })).toEqual(['common']);
      expect(await edit({ vendor: 'V2' })).toEqual(['common', 'main', 'vendor']);
    },
  );
});

describe('chunkImportMap importers', () => {
  const cwd = resolve('/project');
  const specifier = (id: string) => JSON.stringify(join(cwd, id));
  const importing = (names: string[], id: string) =>
    `import { ${names.join(', ')} } from ${specifier(id)}; globalThis.log([${names.join(', ')}].map((value) => value()).join(' '));`;
  const exporting = (names: string[]) =>
    names.map((name) => `export function ${name}() { return '${name}'; }`).join('\n');

  const installed = (version: string, file: string) =>
    `node_modules/.pnpm/lib@${version}/node_modules/lib/${file}`;
  const lib = (version: string) => ({
    [installed(version, 'index.js')]: `export function lib() { return '${version}'; }`,
    [installed(version, 'lazy.js')]: `globalThis.log('${version}');`,
  });
  const importingLib = (version: string) =>
    `${importing(['lib'], installed(version, 'index.js'))} globalThis.load = () => import(${specifier(installed(version, 'lazy.js'))});`;

  async function build(files: Record<string, string>, group?: RegExp) {
    const modules = Object.entries(files).map(([id, code]) => [join(cwd, id), code]);
    const bundle = await rolldown({
      cwd,
      input: { main: join(cwd, 'main.js'), other: join(cwd, 'other.js') },
      experimental: { chunkImportMap: true },
      plugins: [virtualPlugin(Object.fromEntries(modules))],
    });
    onTestFinished(() => bundle.close());
    return bundle.generate({
      minify: true,
      entryFileNames: '[name]-[hash].js',
      chunkFileNames: '[name]-[hash].js',
      codeSplitting: group ? { groups: [{ name: 'group', test: group }] } : true,
    });
  }

  test('keep their name when the chunk gets another export', async () => {
    const run = async (names: string[]) => {
      const output = await build({
        'shared.js': exporting(['added', 'first', 'second']),
        'main.js': importing(names, 'shared.js'),
        'other.js': importing(['second'], 'shared.js'),
      });
      expect(execute(output, 'main')).toEqual([names.join(' ')]);
      expect(execute(output, 'other')).toEqual(['second']);
      for (const name of chunk(output, 'shared').exports) expect(name).toMatch(/^[\w$]{1,3}$/);
      return output;
    };
    const before = await run(['first', 'second']);
    const after = await run(['added', 'first', 'second']);
    expect(renamed(before, after)).toEqual(['main', 'shared']);
  });

  test('keep their name when the modules of the chunk run in another order', async () => {
    // With this many exports, some of them hash to the same name.
    const names = (file: string) => Array.from({ length: 1700 }, (_, i) => `${file}${i}`);
    const importingAll = (files: string[]) =>
      files.map((file) => importing(names(file), `${file}.js`)).join('\n');
    const run = (files: string[]) =>
      build(
        {
          'a.js': exporting(names('a')),
          'b.js': exporting(names('b')),
          'main.js': importingAll(files),
          'other.js': importingAll(['a', 'b']),
        },
        /[ab]\.js$/,
      );
    expect(renamed(await run(['a', 'b']), await run(['b', 'a']))).toEqual(['group', 'main']);
  });

  test('keep their name when only the local name of an export changes', async () => {
    const run = (local: string) =>
      build({
        'shared.js': `function ${local}() { return 'api'; } export { ${local} as api };`,
        'main.js': importing(['api'], 'shared.js'),
        'other.js': importing(['api'], 'shared.js'),
      });
    expect(renamed(await run('local'), await run('renamed'))).toEqual([]);
  });

  test('keep their name when a package gets a new version', async () => {
    const run = (version: string) =>
      build({
        ...lib(version),
        'main.js': importingLib(version),
        'other.js': importingLib(version),
      });
    expect(renamed(await run('1.0.0'), await run('1.0.1'))).toEqual(['lazy', 'lib']);
  });

  test('load their own version when two versions of a package are installed', async () => {
    const output = await build(
      {
        ...lib('1.0.0'),
        ...lib('2.0.0'),
        'main.js': importingLib('1.0.0'),
        'other.js': importingLib('2.0.0'),
      },
      /index\.js$/,
    );
    expect(execute(output, 'main')).toEqual(['1.0.0']);
    expect(execute(output, 'other')).toEqual(['2.0.0']);
    expect(Object.keys(importMap(output))).toHaveLength(getOutputChunk(output).length);
  });
});
