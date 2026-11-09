import { execFileSync } from 'node:child_process';
import type { OutputChunk, Plugin, RolldownOutput } from 'rolldown';
import { rolldown } from 'rolldown';
import { describe, expect, test } from 'vitest';
import { getOutputAsset, getOutputChunk } from '../src/utils';

const documentUrl = 'https://example.com/';
const sharedExports = ['first', 'second', 'third'];

function fixture({ addExport = false } = {}): Record<string, string> {
  return {
    './shared.js': [
      // Declared ahead of the others, so an order-assigned name would shift every later one.
      addExport ? `export const added = 'added';` : '',
      ...sharedExports.map((name) => `export const ${name} = '${name}';`),
    ].join('\n'),
    './main.js': `import { first, second, third } from './shared.js'; globalThis.log(['main', first, second, third].join(' '));`,
    './main2.js': addExport
      ? `import { added, second } from './shared.js'; globalThis.log(['main2', added, second].join(' '));`
      : `import { second } from './shared.js'; globalThis.log(['main2', second].join(' '));`,
  };
}

function virtualPlugin(modules: Record<string, string>): Plugin {
  return {
    name: 'virtual',
    resolveId(id) {
      return id in modules ? id : undefined;
    },
    load(id) {
      return modules[id];
    },
  };
}

async function build(modules: Record<string, string>): Promise<RolldownOutput> {
  const bundle = await rolldown({
    input: { main: './main.js', main2: './main2.js' },
    experimental: { chunkImportMap: true },
    plugins: [virtualPlugin(modules)],
  });
  try {
    return await bundle.generate({
      format: 'esm',
      minifyInternalExports: true,
      entryFileNames: '[name].js',
      chunkFileNames: '[name]-[hash].js',
    });
  } finally {
    await bundle.close();
  }
}

function chunk(output: RolldownOutput, name: string): OutputChunk {
  const found = getOutputChunk(output).find((chunk) => chunk.name === name);
  expect(found, name).toBeDefined();
  return found!;
}

function importMap(output: RolldownOutput): Record<string, string> {
  const asset = getOutputAsset(output).find((asset) => asset.fileName === 'importmap.json');
  expect(asset).toBeDefined();
  return JSON.parse(String(asset!.source)).imports;
}

function execute(output: RolldownOutput, entryName: string): string[] {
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
        const modules = new Map(chunks.map((chunk) => {
          const identifier = new URL(chunk.fileName, documentUrl).href;
          return [identifier, new SourceTextModule(chunk.code, { context, identifier })];
        }));
        const root = modules.get(new URL(entry, documentUrl).href);
        await root.link((specifier, parent) => {
          const address = new URL(specifier, parent.identifier).href;
          const target = mappings.get(address) ?? address;
          if (!modules.has(target)) throw new Error('Missing import map target: ' + target);
          return modules.get(target);
        });
        await root.evaluate();
        process.stdout.write(JSON.stringify(logs));
      `,
    ],
    {
      input: JSON.stringify({
        chunks: getOutputChunk(output).map(({ fileName, code }) => ({ fileName, code })),
        imports: importMap(output),
        entry: chunk(output, entryName).fileName,
      }),
      encoding: 'utf8',
      stdio: ['pipe', 'pipe', 'pipe'],
    },
  );
  return JSON.parse(result);
}

describe('chunkImportMap with minifyInternalExports', () => {
  test('keeps an importer unchanged when an export is added to a chunk it imports', async () => {
    const before = await build(fixture());
    const after = await build(fixture({ addExport: true }));

    expect(chunk(after, 'shared').code).not.toBe(chunk(before, 'shared').code);
    expect(chunk(after, 'main').code).toBe(chunk(before, 'main').code);
  });

  test('still minifies the internal export names', async () => {
    const output = await build(fixture());
    const names = chunk(output, 'shared').exports;

    expect(names).toHaveLength(sharedExports.length);
    for (const name of names) {
      expect(name).toMatch(/^[\w$]{1,2}$/);
      expect(sharedExports).not.toContain(name);
    }
  });

  test('derives the same names on every build', async () => {
    const first = await build(fixture());
    const second = await build(fixture());

    expect(chunk(second, 'shared').exports).toEqual(chunk(first, 'shared').exports);
  });

  test.each([false, true])('runs the output, addExport=%s', async (addExport) => {
    const output = await build(fixture({ addExport }));

    expect(execute(output, 'main')).toEqual(['main first second third']);
    expect(execute(output, 'main2')).toEqual([addExport ? 'main2 added second' : 'main2 second']);
  });
});
