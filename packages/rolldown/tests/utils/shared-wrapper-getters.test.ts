import {
  rolldown,
  type ModuleInfo,
  type OutputAsset,
  type OutputChunk,
  type TransformExtraOptions,
} from 'rolldown';
import { expect, test } from 'vitest';
import { lazyProp } from '../../src/decorators/lazy';
import type { RenderedChunkMeta } from '../../src/plugin';
import { PlainObjectLike } from '../../src/types/plain-object-like';

const ENTRY_A = 'virt:entry-a.js';
const ENTRY_B = 'virt:entry-b.js';
const DEP_ID = 'virt:dep.js';
const MODULES: Record<string, string> = {
  [ENTRY_A]: `import { value } from '${DEP_ID}';\nexport const outA = value + 1;\n`,
  [ENTRY_B]: `export const outB: number = 100;\n`,
  [DEP_ID]: `console.log('dep');\nexport const value = 41;\n`,
};

function getterOf(obj: object, prop: string): unknown {
  const desc = Object.getOwnPropertyDescriptor(obj, prop);
  const get: unknown = desc ? Reflect.get(desc, 'get') : undefined;
  if (typeof get !== 'function') {
    throw new Error(`Expected getter function on property ${JSON.stringify(prop)}`);
  }
  return get;
}

test('@lazyProp reuses one getter function per class property and supports Object.freeze and subclasses', () => {
  let firstReads = 0;

  class Base extends PlainObjectLike {
    @lazyProp
    get first(): number {
      firstReads += 1;
      return 10;
    }
  }

  class Derived extends Base {
    @lazyProp
    get second(): number {
      return this.first + 5;
    }
  }

  const a = new Derived();
  const b = new Derived();
  const baseOnly = new Base();

  expect(getterOf(a, 'first')).toBe(getterOf(b, 'first'));
  expect(getterOf(a, 'second')).toBe(getterOf(b, 'second'));
  expect(Object.keys(baseOnly)).toEqual(['first']);
  expect(Object.keys(a)).toEqual(['first', 'second']);

  // Freezing an instance before the first read must still allow lazy evaluation and cache the value.
  Object.freeze(a);
  expect(a.second).toBe(15);
  expect(a.first).toBe(10);
  expect(firstReads).toBe(1);
});

test('hook and output wrappers share constant getter functions and preserve descriptor semantics', async () => {
  const transformMetas: TransformExtraOptions[] = [];
  let entryBAstType: string | undefined;
  const moduleInfos: ModuleInfo[] = [];
  const renderMetas: Array<{ code: string; meta: RenderedChunkMeta }> = [];
  const mutableChunks: OutputChunk[] = [];
  const mutableAssets: OutputAsset[] = [];

  const bundle = await rolldown({
    input: { a: ENTRY_A, b: ENTRY_B },
    plugins: [
      {
        name: 'inspect-wrappers',
        buildStart() {
          this.emitFile({ type: 'asset', fileName: 'one.txt', source: 'one' });
          this.emitFile({ type: 'asset', fileName: 'two.txt', source: 'two' });
        },
        resolveId: (id) => (id in MODULES ? id : undefined),
        load: (id) => MODULES[id],
        transform(_code, id, meta) {
          transformMetas.push(meta);
          if (id === ENTRY_B) {
            // Mutating `meta.moduleType` from `'js'` to `'ts'` before reading `meta.ast` must
            // govern TypeScript AST parsing.
            meta.moduleType = 'ts';
            entryBAstType = meta.ast?.type;
            return { code: 'export const outB = 100;\n' };
          }
          return undefined;
        },
        moduleParsed(info) {
          moduleInfos.push(info);
        },
        renderChunk(code, _chunk, _opts, meta) {
          renderMetas.push({ code, meta });
          return null;
        },
        generateBundle(_opts, outBundle) {
          for (const item of Object.values(outBundle)) {
            if (item.type === 'chunk') mutableChunks.push(item);
            else mutableAssets.push(item);
          }
        },
      },
    ],
  });

  const { output } = await bundle.generate({ format: 'esm' });
  await bundle.close();

  expect(transformMetas.length).toBeGreaterThanOrEqual(3);
  expect(getterOf(transformMetas[0], 'magicString')).toBe(
    getterOf(transformMetas[1], 'magicString'),
  );
  expect(getterOf(transformMetas[0], 'ast')).toBe(getterOf(transformMetas[1], 'ast'));
  expect(entryBAstType).toBe('Program');

  // Wrapping `meta` in a Proxy that wraps returned objects must not hit a non-configurable invariant.
  const wrapProxy = <T extends object>(target: T): T =>
    new Proxy(target, {
      get(obj, prop, receiver) {
        const value: unknown = Reflect.get(obj, prop, receiver);
        return typeof value === 'object' && value !== null ? wrapProxy(value) : value;
      },
    });
  const proxiedTransformMeta = wrapProxy(transformMetas[0]);
  expect(proxiedTransformMeta.ast?.type).toBe('Program');
  expect(proxiedTransformMeta.magicString).toBeDefined();

  expect(moduleInfos).toHaveLength(3);
  expect(getterOf(moduleInfos[0], 'code')).toBe(getterOf(moduleInfos[1], 'code'));
  expect(getterOf(moduleInfos[0], 'moduleSideEffects')).toBe(
    getterOf(moduleInfos[1], 'moduleSideEffects'),
  );
  const metaDesc = Object.getOwnPropertyDescriptor(moduleInfos[0], 'meta');
  expect(metaDesc !== undefined && 'value' in metaDesc).toBe(true);

  expect(renderMetas).toHaveLength(2);
  expect(getterOf(renderMetas[0].meta, 'magicString')).toBe(
    getterOf(renderMetas[1].meta, 'magicString'),
  );
  const copiedRenderMeta = Object.defineProperties<RenderedChunkMeta>(
    { chunks: renderMetas[0].meta.chunks },
    Object.getOwnPropertyDescriptors(renderMetas[0].meta),
  );
  expect(copiedRenderMeta.magicString?.toString()).toBe(renderMetas[0].code);

  expect(mutableChunks).toHaveLength(2);
  expect(getterOf(mutableChunks[0], 'code')).toBe(getterOf(mutableChunks[1], 'code'));
  expect(getterOf(mutableChunks[0], 'imports')).toBe(getterOf(mutableChunks[1], 'imports'));

  expect(mutableAssets).toHaveLength(2);
  expect(getterOf(mutableAssets[0], 'source')).toBe(getterOf(mutableAssets[1], 'source'));

  const chunkWithDeps = output.find(
    (item): item is OutputChunk => item.type === 'chunk' && Object.keys(item.modules).length >= 2,
  );
  expect(chunkWithDeps).toBeDefined();
  if (chunkWithDeps) {
    const modEntries = Object.values(chunkWithDeps.modules);
    expect(getterOf(modEntries[0], 'code')).toBe(getterOf(modEntries[1], 'code'));
  }
});
