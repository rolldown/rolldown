import fs from 'node:fs';
import path from 'node:path';
import { describe, expect, test } from 'vitest';
import {
  buildBoth,
  expectInlined,
  expectKeptAsFile,
  runRoots,
  type Modules,
} from '../../src/inline-common-chunks/harness';

const esm = `
  globalThis.__log('shared');
  export let count = 0;
  export function bump() { return ++count; }
`;
const cjs = `
  globalThis.__log('shared');
  exports.count = 0;
  exports.bump = () => ++exports.count;
`;

interface ExportCase {
  name: string;
  entry: string;
  read?: string;
  expected?: string;
  commonjs?: boolean;
  modules?: Modules;
  kept?: string;
  inlined?: string;
}

const cases: ExportCase[] = [
  {
    name: 'an entry re-export keeps its shared chunk and unrelated shared code inlines',
    entry: "export { count } from './shared.js';",
    modules: {
      './b.js':
        "import { bump } from './shared.js'; import './extra.js'; export function advance() { return bump(); }",
      './c.js': "import './extra.js'; globalThis.__log('c');",
      './extra.js': "globalThis.__log('extra');",
    },
    kept: 'shared.js',
    inlined: 'extra.js',
  },
  {
    name: 'named CommonJS re-export through a barrel',
    entry: "export { count } from './mid.js';",
    commonjs: true,
    modules: { './mid.js': "export { count } from './shared.cjs';" },
    expected: '0:1:0',
    kept: 'shared.cjs',
  },
  {
    name: 'entry imported by another entry',
    entry: esm,
    modules: {
      './b.js': "import { bump } from './a.js'; export function advance() { return bump(); }",
    },
    kept: 'a.js',
  },
  {
    name: 'default export of an imported value',
    entry: "import { count } from './shared.js'; export default count;",
    read: 'a.default',
    expected: '0:1:0',
    inlined: 'shared.js',
  },
  {
    name: 'namespace export of a barrel',
    entry: "export * as ns from './mid.js';",
    modules: { './mid.js': "export { count } from './shared.js';" },
    read: 'a.ns.count',
    inlined: 'shared.js',
  },
  {
    name: 'CommonJS re-exports inline when the entry declares the interop namespace',
    entry: `
      export { count, default as lib } from './shared.cjs';
      // The local export makes the entry declare the CommonJS interop namespace.
      export const local = 1;
    `,
    read: '[a.count, a.lib.count].join(",")',
    expected: '0,0:1:0,1',
    commonjs: true,
    inlined: 'shared.cjs',
  },
  {
    name: 'star re-export',
    entry: "export * from './shared.js';",
    kept: 'shared.js',
  },
  {
    name: 'namespace re-export',
    entry: "export * as ns from './shared.js';",
    read: 'a.ns.count',
    kept: 'shared.js',
  },
  {
    name: 'imported default binding exported by name',
    entry: "import count from './shared.js'; export { count };",
    modules: { './shared.js': `${esm}\nexport { count as default };` },
    kept: 'shared.js',
  },
];

describe('inlineChunks with exports-only entry signatures', () => {
  test.each(cases)('$name', async (fixture) => {
    const { commonjs, entry, expected = '0:1:1', inlined, kept, read = 'a.count' } = fixture;
    const modules = {
      './shared.js': esm,
      './shared.cjs': cjs,
      './a.js': entry,
      './b.js': commonjs
        ? "import lib from './shared.cjs'; export function advance() { return lib.bump(); }"
        : "import { bump } from './shared.js'; export function advance() { return bump(); }",
      ...fixture.modules,
    };
    const probe = `
      import * as a from './a.js';
      import { advance } from './b.js';
      globalThis.__log([${read}, advance(), ${read}].join(':'));
    `;
    const extraEntry: Record<string, string> = fixture.modules?.['./c.js'] ? { c: './c.js' } : {};
    const pair = await buildBoth(fixture.name, {
      input: { a: './a.js', b: './b.js', ...extraEntry },
      modules,
      inputOptions: { preserveEntrySignatures: 'exports-only' },
      files: { 'probe.js': probe },
    });

    const dir = path.join(path.dirname(pair.off.dir), 'source');
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(path.join(dir, 'package.json'), '{"type":"module"}');
    for (const [name, source] of Object.entries({ ...modules, 'probe.js': probe })) {
      fs.writeFileSync(path.join(dir, name), source);
    }

    const tail = [...(extraEntry.c ? ['c.js'] : []), 'probe.js'];
    for (const order of [
      ['a.js', 'b.js', ...tail],
      ['b.js', 'a.js', ...tail],
    ]) {
      const native = runRoots({ dir }, order);
      expect(native.error).toBeNull();
      expect(native.logs.at(-1)).toBe(`${expected}:string`);
      expect(runRoots(pair.off, order)).toEqual(native);
      expect(runRoots(pair.on, order)).toEqual(native);
    }
    if (kept && inlined) {
      const files = pair.on.chunks
        .filter((chunk) => chunk.moduleIds.includes(`./${kept}`))
        .map((chunk) => chunk.fileName);
      expect(files).toEqual([kept]);
    } else if (kept) {
      expectKeptAsFile(pair, kept);
    }
    if (inlined) expectInlined(pair, inlined);
  });
});
