import type {
  BindingAssetSource,
  BindingOutputAsset,
  BindingOutputAssetData,
  BindingOutputChunk,
  BindingOutputChunkData,
  BindingOutputs,
  BindingSourceMapData,
} from '../binding.cjs';

/** What the output transforms read of a `BindingOutputChunk`. */
export interface OutputChunkAccess extends Omit<BindingOutputChunk, 'takeData' | 'getMap'> {
  /** The map's JSON, or the map itself when the data was taken. */
  getMap(): string | BindingSourceMapData | null;
}
/** What the output transforms read of a `BindingOutputAsset`. */
export type OutputAssetAccess = Omit<BindingOutputAsset, 'takeData'>;
/** What the output transforms read of `BindingOutputs`. */
export interface OutputsAccess {
  chunks: OutputChunkAccess[];
  assets: OutputAssetAccess[];
  mangleCache?: BindingOutputs['mangleCache'];
}

// `takeData()` moves the data of an output out of its binding object, for a caller that reads every
// field at once (see `takeOutputs`). These classes give the plain data the methods of the binding
// objects, so the rest of the code reads both the same way. Like the binding methods, they return
// a new array or object on each call, because a plugin can change a returned value in place.
// `getMap()` and `getSource()` return the taken map and bytes themselves: they are read once.
// A map that is the JSON of its `.map` asset is that asset's string.

// Native identities are addresses, so negative numbers never match one.
let lastCodeIdentity = 0;

class PlainOutputChunk implements OutputChunkAccess {
  readonly #chunk: BindingOutputChunkData;
  readonly #mapJson: string | null;
  readonly #codeIdentity = --lastCodeIdentity;

  constructor(data: BindingOutputChunkData, mapJson: string | null) {
    this.#chunk = data;
    this.#mapJson = mapJson;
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

  getMap(): string | BindingSourceMapData | null {
    return this.#mapJson ?? this.#chunk.map;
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

class PlainOutputAsset implements OutputAssetAccess {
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

  // The bytes are not copied: the output object reads them once and keeps them.
  getSource(): BindingAssetSource {
    return this.#asset.source;
  }

  getName(): string | null {
    return this.#asset.names[0] ?? null;
  }

  getNames(): Array<string> {
    return [...this.#asset.names];
  }
}

/**
 * The outputs as plain data, moved out of the binding objects: their memory is freed now, not when
 * the GC collects the objects. The binding objects cannot be read after this.
 */
export function takeOutputs({ chunks, assets, mangleCache }: BindingOutputs): OutputsAccess {
  const assetIndex = new Map(assets.map((asset, index) => [asset.getFileName(), index]));
  // Before the assets: a chunk checks that the asset it gets still holds the JSON of its map.
  const chunkData = chunks.map((chunk) => {
    const mapFileName = chunk.getSourcemapFileName();
    const index = mapFileName === null ? undefined : assetIndex.get(mapFileName);
    return { data: chunk.takeData(index === undefined ? null : assets[index]), index };
  });
  const assetData = assets.map((asset) => asset.takeData());
  return {
    chunks: chunkData.map(({ data, index }) => {
      const json = data.mapInAsset ? assetData[index!].source.inner : null;
      return new PlainOutputChunk(
        data,
        json === null || typeof json === 'string' ? json : new TextDecoder().decode(json),
      );
    }),
    assets: assetData.map((data) => new PlainOutputAsset(data)),
    mangleCache,
  };
}
