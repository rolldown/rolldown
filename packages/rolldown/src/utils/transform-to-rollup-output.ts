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
import { type BindingCell, shouldEagerlyFreeOutputs } from './threadless-free';
import { snapshotChunkModules, transformChunkModules } from './transform-rendered-chunk';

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

function transformToRollupOutputChunk(bindingChunk: BindingOutputChunk): OutputChunkImpl {
  return new OutputChunkImpl(bindingChunk);
}

// The binding cell of each mutable bundle item, on threadless WASI only (see
// `releaseOutputBundleItems`).
const mutableItemCells: WeakMap<OutputChunk | OutputAsset, BindingCell<unknown>> = new WeakMap();

function transformToMutableRollupOutputChunk(
  bindingChunk: BindingOutputChunk,
  changed: ChangedOutputs,
  codeCache?: Map<string, OutputCodeCacheEntry>,
): OutputChunk {
  const fileName = bindingChunk.getFileName();
  // The getters reach the wrapper only through this cell, so clearing it
  // leaves a kept item holding plain data.
  const cell: BindingCell<BindingOutputChunk> = { value: bindingChunk };
  const binding = (): BindingOutputChunk => {
    if (cell.value === undefined) {
      throw new Error('This output chunk has already released its binding object');
    }
    return cell.value;
  };
  const chunk = {
    type: 'chunk',
    get code() {
      const current = binding();
      if (!codeCache) return current.getCode();
      const identity = current.getCodeIdentity();
      const hit = codeCache.get(fileName);
      if (hit && hit.identity === identity) return hit.code;
      const code = current.getCode();
      codeCache.set(fileName, { identity, holder: current, code });
      return code;
    },
    get immutable() {
      return binding().getImmutable();
    },
    fileName,
    // Metadata is read lazily: the bundle is rebuilt for every JS `generateBundle`/`writeBundle`
    // hook, and most hooks read only a few fields of a few outputs. Each read crosses NAPI, and
    // the Proxy below caches the first read, so a field is still fetched at most once per hook.
    get name() {
      return binding().getName();
    },
    get modules() {
      // Each getModules() call mints per-module boxes only finalizers reclaim,
      // so snapshot and release them on threadless WASI. Safe because the proxy
      // caches this map and output-hook changes never send `modules` to Rust.
      const bindingModules = binding().getModules();
      return shouldEagerlyFreeOutputs()
        ? snapshotChunkModules(bindingModules)
        : transformChunkModules(bindingModules);
    },
    get imports() {
      return binding().getImports();
    },
    get dynamicImports() {
      return binding().getDynamicImports();
    },
    get exports() {
      return binding().getExports();
    },
    get isEntry() {
      return binding().getIsEntry();
    },
    get facadeModuleId() {
      return binding().getFacadeModuleId() || null;
    },
    get isDynamicEntry() {
      return binding().getIsDynamicEntry();
    },
    get moduleIds() {
      return binding().getModuleIds();
    },
    get map() {
      const map = binding().getMap();
      return map ? transformToRollupSourceMap(map) : null;
    },
    get sourcemapFileName() {
      return binding().getSourcemapFileName() || null;
    },
    get preliminaryFileName() {
      return binding().getPreliminaryFileName();
    },
  } as OutputChunk;
  const cache: Record<string | symbol, any> = {};
  let assigned: Set<string | symbol> | undefined;
  const proxy = new Proxy(chunk, {
    get(target, p) {
      if (p in cache) {
        return cache[p];
      }
      const value = target[p as keyof OutputChunk];
      cache[p] = value;
      return value;
    },
    set(_target, p, newValue): boolean {
      if (p === 'fileName' && newValue !== (cache.fileName ?? fileName)) {
        if (newValue === fileName && !assigned?.has('immutable')) delete cache.immutable;
        else cache.immutable = false;
      }
      cache[p] = newValue;
      if (!assigned) {
        const names = new Set<string | symbol>();
        assigned = names;
        // The proxy's set trap must not capture the raw wrapper: a kept
        // chunk would retain its instance even after the cell is cleared.
        changed.updated.set(fileName, () => collectChunkChange(binding(), chunk, cache, names));
      }
      assigned.add(p);
      return true;
    },
    has(target, p): boolean {
      if (p in cache) return true;
      return p in target;
    },
  });
  if (shouldEagerlyFreeOutputs()) mutableItemCells.set(proxy, cell);
  return proxy;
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
  bindingChunk: BindingOutputChunk,
  original: OutputChunk,
  cache: Record<string | symbol, any>,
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
  const change: JsOutputChunk = {
    filename: 'fileName' in cache ? cache.fileName : original.fileName,
    isEntry: 'isEntry' in cache ? cache.isEntry : original.isEntry,
  };
  let isChanged = change.filename !== original.fileName || change.isEntry !== original.isEntry;
  if (
    assigned.has('immutable') &&
    cache.immutable !== (change.filename === original.fileName && original.immutable)
  ) {
    change.immutable = cache.immutable;
    isChanged = true;
  }
  // A string the plugin read cannot have changed.
  if (assigned.has('code')) {
    if (typeof cache.code !== 'string') {
      throw invalidChunkProperty(original.fileName, 'code', 'a string', cache.code);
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
      throw invalidChunkProperty(original.fileName, 'imports', 'an array', cache.imports);
    }
    change.imports = cache.imports;
    isChanged = true;
  }
  if (
    'dynamicImports' in cache &&
    !isSameStrings(cache.dynamicImports, bindingChunk.getDynamicImports())
  ) {
    if (!Array.isArray(cache.dynamicImports)) {
      throw invalidChunkProperty(
        original.fileName,
        'dynamicImports',
        'an array',
        cache.dynamicImports,
      );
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

function transformToRollupOutputAsset(bindingAsset: BindingOutputAsset): OutputAssetImpl {
  return new OutputAssetImpl(bindingAsset);
}

function transformToMutableRollupOutputAsset(
  bindingAsset: BindingOutputAsset,
  changed: ChangedOutputs,
): OutputAsset {
  const fileName = bindingAsset.getFileName();
  // The getters reach the wrapper only through this cell, so clearing it
  // leaves a kept item holding plain data.
  const cell: BindingCell<BindingOutputAsset> = { value: bindingAsset };
  const binding = (): BindingOutputAsset => {
    if (cell.value === undefined) {
      throw new Error('This output asset has already released its binding object');
    }
    return cell.value;
  };
  const asset = {
    type: 'asset',
    get immutable() {
      return binding().getImmutable();
    },
    fileName,
    // Lazy for the same reason as chunk metadata above.
    get originalFileName() {
      return binding().getOriginalFileName() || null;
    },
    get originalFileNames() {
      return binding().getOriginalFileNames();
    },
    get source(): AssetSource {
      return transformAssetSource(binding().getSource());
    },
    get name() {
      return binding().getName() ?? undefined;
    },
    get names() {
      return binding().getNames();
    },
  } as OutputAsset;
  const cache: Record<string | symbol, any> = {};
  let immutableAssigned = false;
  const proxy = new Proxy(asset, {
    get(target, p) {
      if (p in cache) {
        return cache[p];
      }
      const value = target[p as keyof OutputAsset];
      cache[p] = value;
      return value;
    },
    set(_target, p, newValue): boolean {
      if (p === 'immutable') immutableAssigned = true;
      if (p === 'fileName' && newValue !== (cache.fileName ?? fileName)) {
        if (newValue === fileName && !immutableAssigned) delete cache.immutable;
        else cache.immutable = false;
      }
      cache[p] = newValue;
      if (p !== 'immutable' || changed.updated.has(fileName) || newValue !== asset.immutable) {
        changed.updated.set(fileName, immutableAssigned);
      }
      return true;
    },
  });
  if (shouldEagerlyFreeOutputs()) mutableItemCells.set(proxy, cell);
  return proxy;
}

/**
 * The native side of an output is only freed when V8 collects its JS wrapper. Telling V8 how much
 * memory that is keeps it from waiting forever on an almost empty JS heap.
 */
export function trackOutputExternalMemory(output: BindingOutputs): void {
  for (const chunk of output.chunks) chunk.trackExternalMemory();
  for (const asset of output.assets) asset.trackExternalMemory();
}

export function transformToRollupOutput(output: BindingOutputs): RolldownOutput {
  const { chunks, assets } = output;
  const chunkItems = chunks.map((chunk) => transformToRollupOutputChunk(chunk));
  const assetItems = assets.map((asset) => transformToRollupOutputAsset(asset));
  const outputItems: (OutputChunk | OutputAsset)[] = [...chunkItems, ...assetItems];
  const transformed = {
    output: outputItems,
  } as RolldownOutput;
  if (output.mangleCache !== undefined) {
    transformed.mangleCache = output.mangleCache;
  }
  if (shouldEagerlyFreeOutputs()) {
    for (const item of [...chunkItems, ...assetItems]) {
      // Cache every lazy field, then drop the binding wrapper. Runs after
      // `output.mangleCache` is copied, so the release is the final native read.
      item.releaseBindings();
    }
  }
  return transformed;
}

function transformToMutableRollupOutput(
  output: BindingOutputs,
  changed: ChangedOutputs,
  codeCache?: Map<string, OutputCodeCacheEntry>,
): RolldownOutput {
  const { chunks, assets } = output;
  return {
    output: [
      ...chunks.map((chunk) => transformToMutableRollupOutputChunk(chunk, changed, codeCache)),
      ...assets.map((asset) => transformToMutableRollupOutputAsset(asset, changed)),
    ],
  } as RolldownOutput;
}

export function transformToOutputBundle(
  context: MinimalPluginContext,
  output: BindingOutputs,
  changed: ChangedOutputs,
  codeCache?: Map<string, OutputCodeCacheEntry>,
): OutputBundle {
  const bundle = Object.fromEntries(
    transformToMutableRollupOutput(output, changed, codeCache).output.map((item) => [
      item.fileName,
      item,
    ]),
  );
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

// The getter-backed fields of `transformToMutableRollupOutputChunk` /
// `transformToMutableRollupOutputAsset`; every other field is copied up front.
const LAZY_MUTABLE_CHUNK_FIELDS = [
  'code',
  'immutable',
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
] as const satisfies readonly (keyof OutputChunk)[];

const LAZY_MUTABLE_ASSET_FIELDS = [
  'immutable',
  'originalFileName',
  'originalFileNames',
  'source',
  'name',
  'names',
] as const satisfies readonly (keyof OutputAsset)[];

/**
 * Read every getter-backed field of the hook's bundle items through their
 * proxies, which cache what they read, then detach each item's binding
 * wrapper. On threadless WASI the items' boxes are dropped when
 * `generateBundle` / `writeBundle` settles, and Rollup lets a plugin keep the
 * bundle past the hook, so a kept item must neither read them afterwards nor
 * hold the wrapper, whose methods pin the instance's Memory. Pass the items as
 * created: one the plugin deleted from the bundle can still be kept.
 * See internal-docs/workerd-managed-instance/implementation.md.
 */
export function releaseOutputBundleItems(items: readonly (OutputChunk | OutputAsset)[]): void {
  for (const item of items) {
    const fields = item.type === 'asset' ? LAZY_MUTABLE_ASSET_FIELDS : LAZY_MUTABLE_CHUNK_FIELDS;
    for (const field of fields) {
      try {
        void (item as unknown as Record<string, unknown>)[field];
      } catch {
        // A later read of this field throws the released-binding error
        // instead; cleanup must not replace the hook's own outcome.
      }
    }
    const cell = mutableItemCells.get(item);
    if (cell !== undefined) cell.value = undefined;
  }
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
