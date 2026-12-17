import os from 'node:os';
import { isWasiTest } from 'rolldown-tests/utils';
import { parse, parseSync, rawTransferSupported, Visitor } from 'rolldown/utils';
import type { ParserOptions } from 'rolldown/utils';
import { expect, test } from 'vitest';

test('parse non json value', async () => {
  const result = await parse('foo.js', '1n');
  expect(result.program.body[0]).toMatchInlineSnapshot(`
    {
      "end": 2,
      "expression": {
        "bigint": "1",
        "end": 2,
        "raw": "1n",
        "start": 0,
        "type": "Literal",
        "value": 1n,
      },
      "start": 0,
      "type": "ExpressionStatement",
    }
  `);
});

test('parseSync non json value', () => {
  const result = parseSync('foo.js', '1n');
  expect(result.program.body[0]).toMatchInlineSnapshot(`
    {
      "end": 2,
      "expression": {
        "bigint": "1",
        "end": 2,
        "raw": "1n",
        "start": 0,
        "type": "Literal",
        "value": 1n,
      },
      "start": 0,
      "type": "ExpressionStatement",
    }
  `);
});

test('parseSync records source-phase imports and reexports', () => {
  const result = parseSync('foo.js', 'import source wasm from "./dep.wasm"; export { wasm };');
  const sourceName = { kind: 'Source', name: null, start: 14, end: 18 };

  expect(result.errors).toEqual([]);
  expect(result.module.staticImports[0]?.entries[0]?.importName).toEqual(sourceName);
  expect(result.module.staticExports[0]?.entries[0]?.importName).toEqual(sourceName);
});

test('parseSync exposes structured diagnostic codes on OxcError', () => {
  const coded = parseSync('foo.ts', 'namespace N { export = value; }');
  expect(coded.errors[0]?.code).toEqual({ scope: 'TS', name: '1063' });

  const uncoded = parseSync('foo.js', 'const = 1;');
  expect(uncoded.errors[0]?.code).toBeNull();
});

test('Visitor is supported', () => {
  const result = parseSync('foo.js', 'function greet() { return 1; }');
  const order: string[] = [];
  const visitor = new Visitor({
    FunctionDeclaration() {
      order.push('enter');
    },
    'FunctionDeclaration:exit'() {
      order.push('exit');
    },
  });
  visitor.visit(result.program);
  expect(order).toEqual(['enter', 'exit']);
});

const rawTransferCases: Array<[filename: string, code: string, options?: ParserOptions]> = [
  [
    'foo.js',
    [
      '#!/usr/bin/env node',
      '// café 🚀',
      'import a, { b as c } from "./dep.js";',
      'import source wasm from "./mod.wasm";',
      'export const big = 12345678901234567890n;',
      'export const re = /foo\\d+/gi;',
      'export const lazy = () => import("./lazy.js");',
      'export const url = import.meta.url;',
      'export { a, c, wasm };',
    ].join('\n'),
  ],
  [
    'foo.ts',
    '#!/usr/bin/env tsx\nexport function greet(name: string): string { return `hi ${name} 🎉`; }\nnamespace N { export = value; }',
    { showSemanticErrors: true },
  ],
  [
    'foo.jsx',
    'export const App = () => (<div title="café">{(name)}</div>);',
    { preserveParens: false },
  ],
  ['foo.tsx', 'export const El: React.FC = () => <span />;\nconst broken = ;'],
];

// The wasm binding does not support raw transfer.
test.skipIf(isWasiTest)('raw transfer returns the same result as JSON', async () => {
  expect(rawTransferSupported()).toBe(true);
  for (const parseFn of [parseSync, parse]) {
    for (const [filename, code, options] of rawTransferCases) {
      const json = await parseFn(filename, code, { ...options, rawTransfer: false });
      const raw = await parseFn(filename, code, { ...options, rawTransfer: true });
      const auto = await parseFn(filename, code, options);
      for (const key of ['program', 'module', 'comments', 'errors'] as const) {
        expect(raw[key]).toEqual(json[key]);
        expect(auto[key]).toEqual(json[key]);
      }
    }
  }
});

// The wasm binding does not support raw transfer.
test.skipIf(isWasiTest)('range uses JSON unless rawTransfer is set', async () => {
  const code = '#!/x\n// c\nexport const x = 1;';
  for (const parseFn of [parseSync, parse]) {
    const json = await parseFn('foo.js', code, { range: true, rawTransfer: false });
    const raw = await parseFn('foo.js', code, { range: true, rawTransfer: true });
    const auto = await parseFn('foo.js', code, { range: true });
    expect(raw.program).toEqual(json.program);
    expect(raw.comments[0]).toHaveProperty('range', [0, 4]);
    expect(raw.comments[1]).toHaveProperty('range', [5, 9]);
    expect(json.comments[0]).not.toHaveProperty('range');
    expect(auto.comments).toEqual(json.comments);
  }
});

// The wasm binding does not support raw transfer.
test.skipIf(isWasiTest)('parse uses the options it was called with while queued', async () => {
  const options: ParserOptions = { lang: 'ts' };
  const busy = Array.from({ length: os.availableParallelism() }, () =>
    parse('busy.js', 'export const busy = 1;'),
  );
  const queued = parse('foo.js', 'const value: number = 1;', options);
  options.lang = 'js';
  await Promise.all(busy);
  expect((await queued).errors).toEqual([]);
});

// The wasm binding does not support raw transfer.
test.skipIf(isWasiTest)(
  'raw transfer falls back to JSON for an AST too deep to deserialize',
  async () => {
    const code = `${'a + '.repeat(5000)}a;`;
    for (const parseFn of [parseSync, parse]) {
      await expect(async () => parseFn('foo.js', code, { rawTransfer: true })).rejects.toThrow(
        RangeError,
      );
      const result = await parseFn('foo.js', code);
      expect(result.errors).toEqual([]);
      expect(result.program.body).toHaveLength(1);
    }
  },
);

test.skipIf(!isWasiTest)('rawTransfer: true throws with the wasm binding', async () => {
  expect(rawTransferSupported()).toBe(false);
  expect(() => parseSync('foo.js', '1n', { rawTransfer: true })).toThrow(
    '`rawTransfer` option is not supported',
  );
  await expect(parse('foo.js', '1n', { rawTransfer: true })).rejects.toThrow(
    '`rawTransfer` option is not supported',
  );
});
