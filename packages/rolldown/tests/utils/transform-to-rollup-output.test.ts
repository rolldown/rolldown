import { expect, test, vi } from 'vitest';
import type { BindingOutputAsset, BindingOutputChunk, BindingOutputs } from '../../src/binding.cjs';
import type { MinimalPluginContext } from '../../src/plugin/minimal-plugin-context';
import type { OutputAsset, OutputChunk } from '../../src/types/rolldown-output';
import {
  type ChangedOutputs,
  collectChangedBundle,
  transformToOutputBundle,
  transformToRollupSourceMap,
} from '../../src/utils/transform-to-rollup-output';

test('SourceMap.toUrl encodes non-ASCII UTF-8 in multiple chunks without Buffer', () => {
  const map = transformToRollupSourceMap(
    JSON.stringify({
      version: 3,
      file: 'bundle.js',
      sources: ['こんにちは.ts'],
      sourcesContent: ['🌍'.repeat(0x4000)],
      names: [],
      mappings: '',
    }),
  );
  const json = map.toString();
  const expectedUrl = `data:application/json;charset=utf-8;base64,${Buffer.from(json, 'utf-8').toString('base64')}`;
  const bufferDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'Buffer');
  const btoaSpy = vi.spyOn(globalThis, 'btoa');

  try {
    Object.defineProperty(globalThis, 'Buffer', {
      configurable: true,
      value: undefined,
      writable: true,
    });

    expect(map.toUrl()).toBe(expectedUrl);
    expect(btoaSpy.mock.calls.length).toBeGreaterThan(1);
  } finally {
    if (bufferDescriptor === undefined) {
      Reflect.deleteProperty(globalThis, 'Buffer');
    } else {
      Object.defineProperty(globalThis, 'Buffer', bufferDescriptor);
    }
    btoaSpy.mockRestore();
  }
});

// Stands in for the native `BindingOutputChunk` and records which of its getters run, that is,
// which values are copied out of Rust.
function nativeChunk(fileName: string, imports: string[], calls: string[]) {
  const map = { version: 3, file: fileName, sources: ['a.ts'], names: ['a'], mappings: 'AAAAA' };
  const record =
    <T>(name: string, value: () => T) =>
    () => {
      calls.push(`${fileName}:${name}`);
      return value();
    };
  return {
    getFileName: record('getFileName', () => fileName),
    getImmutable: record('getImmutable', () => false),
    getName: record('getName', () => fileName.replace('.js', '')),
    getExports: record('getExports', () => []),
    getIsEntry: record('getIsEntry', () => false),
    getFacadeModuleId: record('getFacadeModuleId', () => null),
    getIsDynamicEntry: record('getIsDynamicEntry', () => false),
    getSourcemapFileName: record('getSourcemapFileName', () => `${fileName}.map`),
    getPreliminaryFileName: record('getPreliminaryFileName', () => fileName),
    getCode: record('getCode', () => `// ${fileName}\n`),
    getCodeIdentity: record('getCodeIdentity', () => 1),
    getModules: record('getModules', () => ({ keys: [], values: [] })),
    getImports: record('getImports', () => [...imports]),
    getDynamicImports: record('getDynamicImports', () => []),
    getModuleIds: record('getModuleIds', () => []),
    getMap: record('getMap', () => JSON.stringify(map)),
  } as unknown as BindingOutputChunk;
}

function outputBundle(calls: string[]) {
  const changed: ChangedOutputs = { updated: new Map(), deleted: new Set() };
  const outputs: BindingOutputs = {
    chunks: [
      nativeChunk('a.js', ['b.js', 'style.js'], calls),
      nativeChunk('b.js', [], calls),
      nativeChunk('style.js', [], calls),
    ],
    assets: [],
  };
  const bundle = transformToOutputBundle({} as MinimalPluginContext, outputs, changed);
  const chunk = (fileName: string) => bundle[fileName] as OutputChunk;
  return { bundle, changed, chunk };
}

const copiedOut = (calls: string[]) =>
  calls.filter((call) => /:get(Code|Map|ModuleIds|Modules)$/.test(call));

test('a chunk assigned the values it had is not sent back, and its code and map are not copied', () => {
  const calls: string[] = [];
  const { bundle, changed, chunk } = outputBundle(calls);
  for (const fileName of ['a.js', 'b.js', 'style.js']) {
    chunk(fileName).imports = chunk(fileName).imports.filter(() => true);
    chunk(fileName).isEntry = chunk(fileName).isEntry;
    chunk(fileName).fileName = chunk(fileName).fileName;
  }
  expect(collectChangedBundle(changed, bundle).changes).toStrictEqual({});
  expect(copiedOut(calls)).toStrictEqual([]);
});

test('only the properties a plugin changed are sent back', () => {
  const calls: string[] = [];
  const { bundle, changed, chunk } = outputBundle(calls);
  // What Vite's `vite:css-post` does with a pure CSS chunk.
  for (const fileName of ['a.js', 'b.js', 'style.js']) {
    chunk(fileName).imports = chunk(fileName).imports.filter((name) => name !== 'style.js');
  }
  chunk('a.js').code = '// a.js without style.js\n';
  delete bundle['style.js'];

  const { changes, deleted } = collectChangedBundle(changed, bundle);
  expect(changes).toStrictEqual({
    'a.js': {
      filename: 'a.js',
      isEntry: false,
      code: '// a.js without style.js\n',
      imports: ['b.js'],
    },
  });
  expect([...deleted]).toStrictEqual(['style.js']);
  expect(copiedOut(calls)).toStrictEqual([]);
});

test('a read map or array may be changed in place, so it is sent back with an assigned chunk', () => {
  const calls: string[] = [];
  const { bundle, changed, chunk } = outputBundle(calls);
  chunk('a.js').imports.push('extra.js');
  chunk('a.js').map!.names.push('extra');
  chunk('a.js').isEntry = true;
  chunk('b.js').map = null;
  chunk('style.js').fileName = 'renamed.js';

  const { changes } = collectChangedBundle(changed, bundle);
  expect(Object.keys(changes)).toStrictEqual(['a.js', 'b.js', 'style.js']);
  const a = changes['a.js'];
  expect(a).toMatchObject({
    filename: 'a.js',
    isEntry: true,
    imports: ['b.js', 'style.js', 'extra.js'],
  });
  expect(a).not.toHaveProperty('code');
  expect('map' in a && a.map).toMatchObject({ names: ['a', 'extra'], mappings: 'AAAAA' });
  expect(changes['b.js']).toStrictEqual({ filename: 'b.js', isEntry: false, map: null });
  expect(changes['style.js']).toStrictEqual({ filename: 'renamed.js', isEntry: false });
  // Only the maps the plugin read were copied out.
  expect(copiedOut(calls)).toStrictEqual(['a.js:getMap']);
});

test('a mutable chunk acts as a plain object and reads a field only when it is used', () => {
  const calls: string[] = [];
  const { chunk } = outputBundle(calls);
  const a = chunk('a.js');
  expect(Object.keys(a)).toStrictEqual([
    'type',
    'code',
    'immutable',
    'fileName',
    'name',
    'modules',
    'imports',
    'dynamicImports',
    'exports',
    'isEntry',
    'facadeModuleId',
    'isDynamicEntry',
    'moduleIds',
    'map',
    'sourcemapFileName',
    'preliminaryFileName',
  ]);
  const descriptor = Object.getOwnPropertyDescriptor(a, 'code')!;
  expect(descriptor).toMatchObject({ enumerable: true, configurable: true, set: undefined });
  expect(copiedOut(calls)).toStrictEqual([]);

  expect(descriptor.get!()).toBe('// a.js\n');
  expect({ ...a }).toMatchObject({ code: '// a.js\n', imports: ['b.js', 'style.js'] });
  expect(copiedOut(calls).filter((call) => call === 'a.js:getCode')).toStrictEqual([
    'a.js:getCode',
  ]);

  // A deleted field stays deleted, as on a plain object.
  const b = chunk('b.js');
  delete (b as Partial<OutputChunk>).moduleIds;
  expect('moduleIds' in b).toBe(false);
  expect(b.moduleIds).toBeUndefined();
});

// Plugins copy outputs, such as with `Object.defineProperties({}, Object.getOwnPropertyDescriptors(chunk))`.
test('a copy of a mutable output has the fields of the output', () => {
  const { chunk } = outputBundle([]);
  const a = chunk('a.js');
  a.code = '// changed\n';
  const spread: Record<string, unknown> = { ...a };
  const copy: Record<string, unknown> = Object.defineProperties(
    {},
    Object.getOwnPropertyDescriptors(a),
  );
  expect(Object.keys(copy)).toStrictEqual(Object.keys(spread));
  for (const key of Object.keys(spread)) {
    expect(copy[key], key).toStrictEqual(spread[key]);
  }
  expect(spread.code).toBe('// changed\n');
});

test('a mutable asset acts as a plain object', () => {
  const changed: ChangedOutputs = { updated: new Map(), deleted: new Set() };
  const asset = {
    getFileName: () => 'a.svg',
    getImmutable: () => false,
    getOriginalFileName: () => null,
    getOriginalFileNames: () => [],
    getSource: () => ({ inner: '<svg/>' }),
    getName: () => 'a.svg',
    getNames: () => ['a.svg'],
  } as unknown as BindingOutputAsset;
  const bundle = transformToOutputBundle(
    {} as MinimalPluginContext,
    { chunks: [], assets: [asset] } as unknown as BindingOutputs,
    changed,
  );
  const a = bundle['a.svg'] as OutputAsset;
  expect(Object.keys(a)).toStrictEqual([
    'type',
    'immutable',
    'fileName',
    'originalFileName',
    'originalFileNames',
    'source',
    'name',
    'names',
  ]);
  expect({ ...a }).toMatchObject({ immutable: false, source: '<svg/>', names: ['a.svg'] });
  const copy: Record<string, unknown> = Object.defineProperties(
    {},
    Object.getOwnPropertyDescriptors(a),
  );
  expect({ ...copy }).toStrictEqual({ ...a });
  a.source = '<svg></svg>';
  expect(collectChangedBundle(changed, bundle).changes).toStrictEqual({
    'a.svg': {
      filename: 'a.svg',
      immutable: undefined,
      originalFileNames: [],
      source: { inner: '<svg></svg>' },
      names: ['a.svg'],
    },
  });
});

test('a frozen or sealed mutable output can still be read and copied', () => {
  const calls: string[] = [];
  const { chunk } = outputBundle(calls);
  const a: OutputChunk = Object.freeze(chunk('a.js'));
  const b = Object.seal(chunk('b.js'));
  expect(Object.isFrozen(a)).toBe(true);
  expect(Object.isSealed(b)).toBe(true);
  expect(Object.isFrozen(b)).toBe(false);
  // Lazy fields stay getters, as on an object with getters, and are read only when used.
  expect(Object.getOwnPropertyDescriptor(a, 'code')).toMatchObject({
    enumerable: true,
    configurable: false,
    set: undefined,
  });
  expect(Object.getOwnPropertyDescriptor(a, 'fileName')).toStrictEqual({
    value: 'a.js',
    writable: false,
    enumerable: true,
    configurable: false,
  });
  expect(copiedOut(calls)).toStrictEqual([]);

  expect({ ...a }).toMatchObject({ code: '// a.js\n', imports: ['b.js', 'style.js'] });
  expect(Object.keys(Object.getOwnPropertyDescriptors(b))).toStrictEqual(Object.keys(b));
  expect(b.code).toBe('// b.js\n');
  // A getter without a setter cannot be assigned once it is not configurable.
  expect(() => {
    a.code = '';
  }).toThrow(TypeError);
  expect(() => {
    b.code = '';
  }).toThrow(TypeError);
  b.fileName = 'renamed.js';
  expect(b.fileName).toBe('renamed.js');
});

test('a field redefined with `Object.defineProperty` reads as defined', () => {
  const calls: string[] = [];
  const { bundle, changed, chunk } = outputBundle(calls);
  const a = chunk('a.js');
  Object.defineProperty(a, 'code', { value: '// defined\n' });
  expect(a.code).toBe('// defined\n');
  expect({ ...a }.code).toBe('// defined\n');
  expect(Object.getOwnPropertyDescriptor(a, 'code')).toStrictEqual({
    value: '// defined\n',
    writable: false,
    enumerable: true,
    configurable: true,
  });
  // As for an object with getters, only an assignment marks the chunk as changed, and the read
  // value of a field that may change in place, such as `map`, is then sent back.
  const b = chunk('b.js');
  Object.defineProperty(b, 'map', { value: null });
  expect(b.map).toBeNull();
  expect(collectChangedBundle(changed, bundle).changes).toStrictEqual({});
  b.name = 'renamed';
  expect(collectChangedBundle(changed, bundle).changes).toStrictEqual({
    'b.js': { filename: 'b.js', isEntry: false, map: null },
  });
  expect(copiedOut(calls).filter((call) => call.startsWith('b.js:'))).toStrictEqual([]);

  // A field read before it is redefined keeps the value read.
  const style = chunk('style.js');
  expect(style.imports).toStrictEqual([]);
  Object.defineProperty(style, 'imports', { value: ['a.js'] });
  expect(style.imports).toStrictEqual([]);
});

test('a field deleted after it is read keeps the value read', () => {
  const { chunk } = outputBundle([]);
  const a = chunk('a.js');
  expect(a.code).toBe('// a.js\n');
  delete (a as Partial<OutputChunk>).code;
  expect(Object.keys(a)).not.toContain('code');
  expect(Object.getOwnPropertyDescriptor(a, 'code')).toBeUndefined();
  expect('code' in a).toBe(true);
  expect(a.code).toBe('// a.js\n');
});
