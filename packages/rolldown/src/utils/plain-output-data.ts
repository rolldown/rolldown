import {
  type BindingAssetSource,
  type BindingOutputAsset,
  type BindingOutputAssetData,
  type BindingOutputChunk,
  type BindingOutputChunkData,
  type BindingOutputs,
  trackOutputExternalMemory,
} from '../binding.cjs';

// A wasm build returns its outputs as plain data, because the GC does not see Wasm memory (see
// `output_chunk_for_js` in `crates/rolldown_binding`). These classes give the plain data the
// methods of the binding objects, so the rest of the code reads both the same way. Like the
// binding methods, they return a new array or object on each call, because a plugin can change a
// returned value in place.

// Native identities are addresses, so negative numbers never match one.
let lastCodeIdentity = 0;

class PlainOutputChunk implements BindingOutputChunk {
  readonly #chunk: BindingOutputChunkData;
  readonly #codeIdentity = --lastCodeIdentity;

  constructor(data: BindingOutputChunkData) {
    this.#chunk = data;
  }

  getIsEntry(): boolean {
    return this.#chunk.isEntry;
  }

  getIsDynamicEntry(): boolean {
    return this.#chunk.isDynamicEntry;
  }

  getFacadeModuleId(): string | null {
    return this.#chunk.facadeModuleId;
  }

  getModuleIds(): Array<string> {
    return [...this.#chunk.moduleIds];
  }

  getExports(): Array<string> {
    return [...this.#chunk.exports];
  }

  getContentByteLength(): number {
    return this.#chunk.contentByteLength;
  }

  getFileName(): string {
    return this.#chunk.fileName;
  }

  getModuleKeys(): Array<string> {
    return [...this.#chunk.modules.keys];
  }

  getModuleCode(index: number): string | null {
    return this.#chunk.modules.values[index].code ?? null;
  }

  getModuleRenderedLength(index: number): number {
    return this.#chunk.modules.values[index].renderedLength;
  }

  getModuleRenderedExports(index: number): Array<string> {
    return [...this.#chunk.modules.values[index].renderedExports];
  }

  getImports(): Array<string> {
    return [...this.#chunk.imports];
  }

  getDynamicImports(): Array<string> {
    return [...this.#chunk.dynamicImports];
  }

  getImmutable(): boolean {
    return this.#chunk.immutable;
  }

  getCode(): string {
    return this.#chunk.code;
  }

  getCodeIdentity(): number {
    return this.#codeIdentity;
  }

  getMap(): string | null {
    return this.#chunk.map;
  }

  getSourcemapFileName(): string | null {
    return this.#chunk.sourcemapFileName;
  }

  getPreliminaryFileName(): string {
    return this.#chunk.preliminaryFileName;
  }

  getName(): string {
    return this.#chunk.name;
  }
}

class PlainOutputAsset implements BindingOutputAsset {
  readonly #asset: BindingOutputAssetData;

  constructor(data: BindingOutputAssetData) {
    this.#asset = data;
  }

  getContentByteLength(): number {
    return this.#asset.contentByteLength;
  }

  getFileName(): string {
    return this.#asset.fileName;
  }

  getImmutable(): boolean {
    return this.#asset.immutable;
  }

  getOriginalFileName(): string | null {
    return this.#asset.originalFileNames[0] ?? null;
  }

  getOriginalFileNames(): Array<string> {
    return [...this.#asset.originalFileNames];
  }

  getSource(): BindingAssetSource {
    const { inner } = this.#asset.source;
    return { inner: typeof inner === 'string' ? inner : inner.slice() };
  }

  getName(): string | null {
    return this.#asset.names[0] ?? null;
  }

  getNames(): Array<string> {
    return [...this.#asset.names];
  }
}

export function toBindingOutputChunk(
  chunk: BindingOutputChunk | BindingOutputChunkData,
): BindingOutputChunk {
  return 'code' in chunk ? new PlainOutputChunk(chunk) : chunk;
}

export function toBindingOutputAsset(
  asset: BindingOutputAsset | BindingOutputAssetData,
): BindingOutputAsset {
  return 'source' in asset ? new PlainOutputAsset(asset) : asset;
}

/**
 * `trackOutputExternalMemory` for the outputs that are binding objects. Plain data is already in
 * the JS heap, and the binding takes only its own objects.
 */
export function trackNativeOutputMemory({ chunks, assets }: BindingOutputs): void {
  const nativeChunks = chunks.filter((chunk): chunk is BindingOutputChunk => !('code' in chunk));
  const nativeAssets = assets.filter((asset): asset is BindingOutputAsset => !('source' in asset));
  trackOutputExternalMemory(nativeChunks, nativeAssets);
}
