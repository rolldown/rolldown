import { describe, expect, it, vi } from 'vitest';
import type { RenderedChunkMeta, TransformExtraOptions } from '../src/plugin/index';

const magicStringCalls: string[] = [];
const parseAstCalls: Array<{ code: string; options: unknown }> = [];

vi.mock('../src/binding.cjs', () => ({}));

vi.mock('../src/binding-magic-string', () => ({
  RolldownMagicString: class MockRolldownMagicString {
    code: string;
    constructor(code: string) {
      magicStringCalls.push(code);
      this.code = code;
    }
  },
}));

vi.mock('../src/parse-ast-index', () => ({
  parseAst: (code: string, options: unknown) => {
    parseAstCalls.push({ code, options });
    return { type: 'Program', body: [] };
  },
}));

const { createTransformHookMeta } = await import('../src/plugin/bindingify-build-hooks');
const { createRenderChunkMeta } = await import('../src/plugin/bindingify-output-hooks');

describe('createTransformHookMeta', () => {
  it('exposes plain-object prototype, exact enumerable keys, fallbacks, and own non-enumerable lazy getters', () => {
    magicStringCalls.length = 0;
    parseAstCalls.length = 0;

    const meta: TransformExtraOptions = createTransformHookMeta(
      { moduleType: 'ts' },
      '/src/a.ts',
      'export const a = 1;',
    );

    expect(Object.getPrototypeOf(meta)).toBe(Object.prototype);
    expect(Object.keys(meta)).toEqual(['moduleType', 'rawId', 'attributes', 'phase']);
    expect(Object.keys({ ...meta })).toEqual(['moduleType', 'rawId', 'attributes', 'phase']);
    expect(Object.getOwnPropertyNames(meta)).toEqual([
      'moduleType',
      'rawId',
      'attributes',
      'phase',
      'magicString',
      'ast',
    ]);
    expect({ ...meta }).toEqual({
      moduleType: 'ts',
      rawId: '/src/a.ts',
      attributes: {},
      phase: 'evaluation',
    });

    const msDesc = Object.getOwnPropertyDescriptor(meta, 'magicString');
    const astDesc = Object.getOwnPropertyDescriptor(meta, 'ast');
    expect(msDesc?.enumerable).toBe(false);
    expect(msDesc?.configurable).toBe(false);
    expect(typeof msDesc?.get).toBe('function');
    expect(astDesc?.enumerable).toBe(false);
    expect(astDesc?.configurable).toBe(false);
    expect(typeof astDesc?.get).toBe('function');

    expect(magicStringCalls).toHaveLength(0);
    expect(parseAstCalls).toHaveLength(0);

    const ms1 = meta.magicString;
    const ms2 = meta.magicString;
    expect(ms1).toBe(ms2);
    expect(magicStringCalls).toEqual(['export const a = 1;']);

    const ast1 = meta.ast!;
    const ast2 = meta.ast!;
    expect(ast1).toBe(ast2);
    expect(ast1.type).toBe('Program');
    expect(parseAstCalls).toEqual([
      { code: 'export const a = 1;', options: { astType: 'ts', lang: 'ts' } },
    ]);
  });

  it('shares lazy instances across descriptor copies in both access orders and ignores clone moduleType mutation', () => {
    magicStringCalls.length = 0;
    parseAstCalls.length = 0;

    const meta1 = createTransformHookMeta(
      {
        moduleType: 'ts',
        rawId: '/src/raw.ts',
        attributes: { type: 'json' },
        sourcePhase: true,
      },
      '/src/raw.ts?rolldown-source',
      'const foo: string = "foo";',
    );

    const copied1 = Object.defineProperties(
      {},
      Object.getOwnPropertyDescriptors(meta1),
    ) as TransformExtraOptions;

    expect(Object.keys({ ...copied1 })).toEqual(['moduleType', 'rawId', 'attributes', 'phase']);
    expect(copied1.rawId).toBe('/src/raw.ts');
    expect(copied1.attributes).toEqual({ type: 'json' });
    expect(copied1.phase).toBe('source');
    expect(magicStringCalls).toHaveLength(0);
    expect(parseAstCalls).toHaveLength(0);

    copied1.moduleType = 'js';
    const copiedAst = copied1.ast;
    const copiedMs = copied1.magicString;
    expect(copiedAst?.type).toBe('Program');
    expect(meta1.ast).toBe(copiedAst);
    expect(meta1.magicString).toBe(copiedMs);
    expect(magicStringCalls).toEqual(['const foo: string = "foo";']);
    expect(parseAstCalls).toEqual([
      { code: 'const foo: string = "foo";', options: { astType: 'ts', lang: 'ts' } },
    ]);

    const meta2 = createTransformHookMeta({ moduleType: 'js' }, '/src/b.js', 'const b = 1;');
    const copied2 = Object.defineProperties(
      {},
      Object.getOwnPropertyDescriptors(meta2),
    ) as TransformExtraOptions;
    expect(meta2.magicString).toBe(copied2.magicString);
    expect(meta2.ast).toBe(copied2.ast);
  });

  it('allows reading lazy getters on a frozen meta receiver', () => {
    magicStringCalls.length = 0;
    parseAstCalls.length = 0;

    const meta = Object.freeze(
      createTransformHookMeta({ moduleType: 'js' }, '/src/frozen.js', 'export const x = 1;'),
    );

    expect(meta.magicString).toBe(meta.magicString);
    expect(meta.ast).toBe(meta.ast);
    expect(magicStringCalls).toHaveLength(1);
    expect(parseAstCalls).toHaveLength(1);
  });
});

describe('createRenderChunkMeta', () => {
  it('shares lazy magicString across descriptor copies and works on frozen receivers', () => {
    magicStringCalls.length = 0;
    const chunks: RenderedChunkMeta['chunks'] = {};
    const meta = createRenderChunkMeta(chunks, 'console.log(1);');

    expect(Object.getPrototypeOf(meta)).toBe(Object.prototype);
    expect(Object.keys(meta)).toEqual(['chunks']);
    const desc = Object.getOwnPropertyDescriptor(meta, 'magicString');
    expect(desc?.enumerable).toBe(false);
    expect(desc?.configurable).toBe(true);

    const copied = Object.defineProperties(
      {},
      Object.getOwnPropertyDescriptors(meta),
    ) as RenderedChunkMeta;
    expect(magicStringCalls).toHaveLength(0);
    expect(copied.magicString).toBe(meta.magicString);
    expect(magicStringCalls).toEqual(['console.log(1);']);

    const frozen = Object.freeze(createRenderChunkMeta(chunks, 'console.log(2);'));
    expect(frozen.magicString).toBe(frozen.magicString);
    expect(magicStringCalls).toHaveLength(2);
  });
});
