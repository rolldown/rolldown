import type {
  BindingOutputAsset,
  BindingOutputChunk,
  BindingOutputs,
  JsChangedOutputs,
  JsOutputAsset,
  JsOutputChunk,
} from '../binding.cjs';
import type { MinimalPluginContext } from '../plugin/minimal-plugin-context';
import type { OutputCodeCacheEntry } from '../plugin/plugin-context-data';
import type { Extends, TypeAssert } from '../types/assert';
import { OutputAssetImpl } from '../types/output-asset-impl';
import type { OutputBundle } from '../types/output-bundle';
import { OutputChunkImpl } from '../types/output-chunk-impl';
import type { OutputAsset, OutputChunk, RolldownOutput, SourceMap } from '../types/rolldown-output';
import { bindingifySourcemap } from '../types/sourcemap';
import { type AssetSource, bindingAssetSource, transformAssetSource } from './asset-source';
import { transformChunkModules } from './transform-rendered-chunk';

export function transformToRollupSourceMap(map: string): SourceMap {
  const parsed: Omit<SourceMap, 'toString' | 'toUrl'> = JSON.parse(map);
  const obj: SourceMap = {
    ...parsed,
    toString() {
      return JSON.stringify(obj);
    },
    toUrl() {
      const json = obj.toString();
      // Browsers and workerd without Node compatibility have no `Buffer`. Each chunk is encoded
      // at once (no full-size binary string); a multiple of 3 bytes leaves padding to the last.
      let base64: string;
      if (typeof Buffer === 'function') {
        base64 = Buffer.from(json, 'utf-8').toString('base64');
      } else {
        const bytes = new TextEncoder().encode(json);
        base64 = '';
        for (let i = 0; i < bytes.length; i += 0x7ffe) {
          base64 += btoa(String.fromCharCode(...bytes.subarray(i, i + 0x7ffe)));
        }
      }
      return `data:application/json;charset=utf-8;base64,${base64}`;
    },
  };
  // Preserve Rollup's legacy property for plugins while serializing the standard `ignoreList`.
  Object.defineProperty(obj, 'x_google_ignoreList', {
    get: () => obj.ignoreList,
    set: (value: number[] | undefined) => {
      obj.ignoreList = value;
    },
  });
  return obj;
}

function transformToRollupOutputChunk(bindingChunk: BindingOutputChunk): OutputChunk {
  return new OutputChunkImpl(bindingChunk);
}

// The bundle is rebuilt for every JS `generateBundle`/`writeBundle` hook, and most hooks read a few
// fields of a few outputs, so a field is read from Rust on first access and cached. The proxy
// target is a plain object with the output's keys, so keys, spreads and `for...in` behave as on a
// plain object; its lazy fields hold `undefined` and are read through these tables. A getter
// closure per field cost several times more with thousands of outputs. A field the plugin
// redefines, or an output it freezes or seals, gets the getter on the target first, so the target
// then behaves as a plain object with getters would.
type FieldReaders<B> = Record<string, (binding: B, handler: OutputHandler<B>) => unknown>;

const CHUNK_READERS: FieldReaders<BindingOutputChunk> = {
  code: (chunk, { fileName, codeCache }) => {
    if (!codeCache) return chunk.getCode();
    const identity = chunk.getCodeIdentity();
    const hit = codeCache.get(fileName);
    if (hit && hit.identity === identity) return hit.code;
    const code = chunk.getCode();
    codeCache.set(fileName, { identity, holder: chunk, code });
    return code;
  },
  immutable: (chunk) => chunk.getImmutable(),
  name: (chunk) => chunk.getName(),
  modules: (chunk) => transformChunkModules(chunk.getModules()),
  imports: (chunk) => chunk.getImports(),
  dynamicImports: (chunk) => chunk.getDynamicImports(),
  exports: (chunk) => chunk.getExports(),
  isEntry: (chunk) => chunk.getIsEntry(),
  facadeModuleId: (chunk) => chunk.getFacadeModuleId() || null,
  isDynamicEntry: (chunk) => chunk.getIsDynamicEntry(),
  moduleIds: (chunk) => chunk.getModuleIds(),
  map: (chunk) => {
    const map = chunk.getMap();
    return map ? transformToRollupSourceMap(map) : null;
  },
  sourcemapFileName: (chunk) => chunk.getSourcemapFileName() || null,
  preliminaryFileName: (chunk) => chunk.getPreliminaryFileName(),
};

const ASSET_READERS: FieldReaders<BindingOutputAsset> = {
  immutable: (asset) => asset.getImmutable(),
  originalFileName: (asset) => asset.getOriginalFileName() || null,
  originalFileNames: (asset) => asset.getOriginalFileNames(),
  source: (asset): AssetSource => transformAssetSource(asset.getSource()),
  name: (asset) => asset.getName() ?? undefined,
  names: (asset) => asset.getNames(),
};

/** The `get`, descriptor and `defineProperty` traps of a mutable output. A subclass adds `set`. */
class OutputHandler<B> {
  cache: Record<string | symbol, any> = {};
  /** Lazy fields given a getter on the target by `defineProperty`. */
  defined: Set<string> | undefined;

  constructor(
    readonly target: object,
    readonly binding: B,
    readonly readers: FieldReaders<B>,
    readonly fileName: string,
    readonly changed: ChangedOutputs,
    readonly codeCache?: Map<string, OutputCodeCacheEntry>,
  ) {}

  isLazy(target: object, p: string | symbol): p is string {
    // A field the plugin deleted stays deleted.
    return (
      typeof p === 'string' &&
      Object.hasOwn(this.readers, p) &&
      Object.hasOwn(target, p) &&
      !this.defined?.has(p)
    );
  }

  /** The field as the target holds it, which is the value in Rust unless the plugin redefined it. */
  original(p: string): any {
    const target = this.target;
    return this.isLazy(target, p) ? this.readers[p](this.binding, this) : target[p as never];
  }

  get(target: object, p: string | symbol): any {
    const cache = this.cache;
    if (p in cache) return cache[p];
    const value = this.isLazy(target, p)
      ? this.readers[p](this.binding, this)
      : target[p as keyof typeof target];
    cache[p] = value;
    return value;
  }

  // A lazy field looks like a getter, as it did when the target had getters. It is configurable,
  // since `defineProperty` makes it a getter on the target before the target can change it.
  getOwnPropertyDescriptor(target: object, p: string | symbol): PropertyDescriptor | undefined {
    const descriptor = Reflect.getOwnPropertyDescriptor(target, p);
    if (descriptor && this.isLazy(target, p)) {
      return {
        get: () => this.get(target, p),
        set: undefined,
        enumerable: descriptor.enumerable,
        configurable: true,
      };
    }
    return descriptor;
  }

  // `Object.freeze`, `Object.seal` and `Object.defineProperty` end here. A Proxy must report a
  // non-configurable property as the target has it, so the target gets the getter of a lazy field
  // before it changes. Reads still go through the cache, and a value defined in place of the
  // getter is read from the target.
  defineProperty(target: object, p: string | symbol, descriptor: PropertyDescriptor): boolean {
    if (this.isLazy(target, p)) {
      const { binding, readers } = this;
      Reflect.defineProperty(target, p, {
        get: () => readers[p](binding, this),
        set: undefined,
        enumerable: Reflect.getOwnPropertyDescriptor(target, p)!.enumerable,
        configurable: true,
      });
      (this.defined ??= new Set()).add(p);
    }
    return Reflect.defineProperty(target, p, descriptor);
  }
}

class ChunkHandler extends OutputHandler<BindingOutputChunk> {
  assigned: Set<string | symbol> | undefined;

  has(target: object, p: string | symbol): boolean {
    return p in this.cache || p in target;
  }

  set(_target: object, p: string | symbol, newValue: any): boolean {
    const { cache, fileName } = this;
    if (p === 'fileName' && newValue !== (cache.fileName ?? fileName)) {
      if (newValue === fileName && !this.assigned?.has('immutable')) delete cache.immutable;
      else cache.immutable = false;
    }
    cache[p] = newValue;
    if (!this.assigned) {
      const assigned = new Set<string | symbol>();
      this.assigned = assigned;
      this.changed.updated.set(fileName, () => collectChunkChange(this, assigned));
    }
    this.assigned.add(p);
    return true;
  }
}

function transformToMutableRollupOutputChunk(
  bindingChunk: BindingOutputChunk,
  changed: ChangedOutputs,
  codeCache?: Map<string, OutputCodeCacheEntry>,
): OutputChunk {
  const fileName = bindingChunk.getFileName();
  const chunk = {
    type: 'chunk',
    code: undefined,
    immutable: undefined,
    fileName,
    name: undefined,
    modules: undefined,
    imports: undefined,
    dynamicImports: undefined,
    exports: undefined,
    isEntry: undefined,
    facadeModuleId: undefined,
    isDynamicEntry: undefined,
    moduleIds: undefined,
    map: undefined,
    sourcemapFileName: undefined,
    preliminaryFileName: undefined,
  } as unknown as OutputChunk;
  return new Proxy<OutputChunk>(
    chunk,
    new ChunkHandler(chunk, bindingChunk, CHUNK_READERS, fileName, changed, codeCache),
  );
}

/**
 * Of the chunk properties that `update_output_chunk` in Rust applies, the ones a plugin changed,
 * or `undefined` when it changed none.
 *
 * Leaving an unread `map` out avoids serializing it in Rust, parsing it here, and parsing it again
 * in Rust. A chunk with no change is not sent at all, so Rust keeps the same chunk data and
 * `outputCodeCache` keeps its code. This matters for Vite's `vite:css-post`: when a build has a
 * pure CSS chunk, it assigns `chunk.imports` of every chunk, mostly to the same file names.
 */
function collectChunkChange(
  handler: ChunkHandler,
  assigned: Set<string | symbol>,
): JsOutputChunk | undefined {
  // Fails type-check when `JsOutputChunk` gains a field that is not listed here.
  // List a field only once this function sends it.
  type _ = TypeAssert<
    Extends<
      keyof JsOutputChunk,
      'filename' | 'isEntry' | 'immutable' | 'code' | 'map' | 'imports' | 'dynamicImports'
    >
  >;
  const { binding: bindingChunk, cache } = handler;
  // A field the plugin redefined is compared with its new value, as plain getters would be.
  const fileName: string = handler.target['fileName' as never];
  const isEntry: boolean = handler.original('isEntry');
  const change: JsOutputChunk = {
    filename: 'fileName' in cache ? cache.fileName : fileName,
    isEntry: 'isEntry' in cache ? cache.isEntry : isEntry,
  };
  let isChanged = change.filename !== fileName || change.isEntry !== isEntry;
  if (
    assigned.has('immutable') &&
    cache.immutable !== (change.filename === fileName && handler.original('immutable'))
  ) {
    change.immutable = cache.immutable;
    isChanged = true;
  }
  // A string the plugin read cannot have changed.
  if (assigned.has('code')) {
    if (typeof cache.code !== 'string') {
      throw invalidChunkProperty(fileName, 'code', 'a string', cache.code);
    }
    change.code = cache.code;
    isChanged = true;
  }
  // A map or an array the plugin read may have been changed in place.
  if ('map' in cache) {
    change.map = cache.map == null ? null : bindingifySourcemap(cache.map);
    isChanged = true;
  }
  if ('imports' in cache && !isSameStrings(cache.imports, bindingChunk.getImports())) {
    if (!Array.isArray(cache.imports)) {
      throw invalidChunkProperty(fileName, 'imports', 'an array', cache.imports);
    }
    change.imports = cache.imports;
    isChanged = true;
  }
  if (
    'dynamicImports' in cache &&
    !isSameStrings(cache.dynamicImports, bindingChunk.getDynamicImports())
  ) {
    if (!Array.isArray(cache.dynamicImports)) {
      throw invalidChunkProperty(fileName, 'dynamicImports', 'an array', cache.dynamicImports);
    }
    change.dynamicImports = cache.dynamicImports;
    isChanged = true;
  }
  return isChanged ? change : undefined;
}

// Rust keeps the old value of a field set to `undefined`, so a wrong type is rejected here.
function invalidChunkProperty(
  fileName: string,
  property: string,
  expected: string,
  value: unknown,
): TypeError {
  return new TypeError(
    `The \`${property}\` property of chunk "${fileName}" must be ${expected}. Received ${value === null ? 'null' : typeof value}.`,
  );
}

function isSameStrings(value: unknown, original: string[]): boolean {
  if (!Array.isArray(value) || value.length !== original.length) return false;
  for (let i = 0; i < original.length; i++) {
    if (value[i] !== original[i]) return false;
  }
  return true;
}

function transformToRollupOutputAsset(bindingAsset: BindingOutputAsset): OutputAsset {
  return new OutputAssetImpl(bindingAsset);
}

class AssetHandler extends OutputHandler<BindingOutputAsset> {
  immutableAssigned = false;

  set(_target: object, p: string | symbol, newValue: any): boolean {
    const { cache, fileName, changed } = this;
    if (p === 'immutable') this.immutableAssigned = true;
    if (p === 'fileName' && newValue !== (cache.fileName ?? fileName)) {
      if (newValue === fileName && !this.immutableAssigned) delete cache.immutable;
      else cache.immutable = false;
    }
    cache[p] = newValue;
    if (
      p !== 'immutable' ||
      changed.updated.has(fileName) ||
      newValue !== this.original('immutable')
    ) {
      changed.updated.set(fileName, this.immutableAssigned);
    }
    return true;
  }
}

function transformToMutableRollupOutputAsset(
  bindingAsset: BindingOutputAsset,
  changed: ChangedOutputs,
): OutputAsset {
  const fileName = bindingAsset.getFileName();
  const asset = {
    type: 'asset',
    immutable: undefined,
    fileName,
    originalFileName: undefined,
    originalFileNames: undefined,
    source: undefined,
    name: undefined,
    names: undefined,
  } as unknown as OutputAsset;
  return new Proxy<OutputAsset>(
    asset,
    new AssetHandler(asset, bindingAsset, ASSET_READERS, fileName, changed),
  );
}

export function transformToRollupOutput(output: BindingOutputs): RolldownOutput {
  const { chunks, assets } = output;
  const transformed = {
    output: [
      ...chunks.map((chunk) => transformToRollupOutputChunk(chunk)),
      ...assets.map((asset) => transformToRollupOutputAsset(asset)),
    ],
  } as RolldownOutput;
  if (output.mangleCache !== undefined) {
    transformed.mangleCache = output.mangleCache;
  }
  return transformed;
}

export function transformToOutputBundle(
  context: MinimalPluginContext,
  output: BindingOutputs,
  changed: ChangedOutputs,
  codeCache?: Map<string, OutputCodeCacheEntry>,
): OutputBundle {
  const bundle: OutputBundle = {};
  for (const chunk of output.chunks) {
    const item = transformToMutableRollupOutputChunk(chunk, changed, codeCache);
    bundle[item.fileName] = item;
  }
  for (const asset of output.assets) {
    const item = transformToMutableRollupOutputAsset(asset, changed);
    bundle[item.fileName] = item;
  }
  return new Proxy(bundle, {
    set(_target, _p, _newValue, _receiver) {
      const originalStackTraceLimit = Error.stackTraceLimit;
      Error.stackTraceLimit = 2;
      const message =
        'This plugin assigns to bundle variable. This is discouraged by Rollup and is not supported by Rolldown. This will be ignored. https://rollupjs.org/plugin-development/#generatebundle:~:text=DANGER,this.emitFile.';
      const stack = new Error(message).stack ?? message;
      Error.stackTraceLimit = originalStackTraceLimit;

      context.warn({
        message: stack,
        code: 'UNSUPPORTED_BUNDLE_ASSIGNMENT',
      });
      return true;
    },
    deleteProperty(target, property): boolean {
      if (typeof property === 'string') {
        changed.deleted.add(property);
      }
      delete target[property as keyof typeof target];
      return true;
    },
  });
}

export interface ChangedOutputs {
  /**
   * For a chunk, the value returns the changed properties. For an asset, it records whether
   * the plugin assigned `immutable`.
   */
  updated: Map<string, (() => JsOutputChunk | undefined) | boolean>;
  deleted: Set<string>;
}

export function collectChangedBundle(
  changed: ChangedOutputs,
  bundle: OutputBundle,
): JsChangedOutputs {
  const changes: Record<string, JsOutputChunk | JsOutputAsset> = {};
  for (const key in bundle) {
    const update = changed.updated.get(key);
    if (changed.deleted.has(key) || update === undefined) {
      continue;
    }
    const item = bundle[key];
    if (item.type === 'asset') {
      changes[key] = {
        filename: item.fileName,
        immutable: update === true ? item.immutable : undefined,
        originalFileNames: item.originalFileNames,
        source: bindingAssetSource(item.source),
        names: item.names,
      };
    } else if (typeof update === 'function') {
      const change = update();
      if (change) {
        changes[key] = change;
      }
    }
  }
  return {
    changes,
    deleted: changed.deleted,
  };
}
