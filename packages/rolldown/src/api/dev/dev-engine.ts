import {
  type BindingBundleState,
  type BindingClientHmrUpdate,
  BindingDevEngine,
  type BindingDevOptions,
  type BindingLazyChunkOutput,
  type BindingModuleInfo,
  BindingRebuildStrategy,
  type BindingResult,
  shutdownAsyncRuntime,
  startAsyncRuntime,
  trackOutputExternalMemory,
} from '../../binding.cjs';
import type { InputOptions } from '../../options/input-options';
import type { OutputOptions } from '../../options/output-options';
import { PluginDriver } from '../../plugin/plugin-driver';
import { createBundlerOptions } from '../../utils/create-bundler-option';
import { normalizeBindingResult, unwrapBindingResult } from '../../utils/error';
import { normalizedStringOrRegex } from '../../utils/normalize-string-or-regex';
import { transformToRollupOutput } from '../../utils/transform-to-rollup-output';
import type { DevOptions } from './dev-options';

/**
 * The part of the binding engine the module graph reads from.
 *
 * Typed structurally instead of as `BindingDevEngine`: a public constructor
 * parameter type is emitted into the public dts, and naming the binding class
 * there would pull the whole binding type chain into the public surface.
 */
interface ModuleGraphSource {
  getModuleInfo(moduleId: string): BindingModuleInfo | null;
  getModuleIds(): Array<string>;
}

/** Read-only view over the engine's module graph, kept current across rebuilds. */
export class DevEngineModuleGraph {
  #inner: ModuleGraphSource;

  constructor(inner: ModuleGraphSource) {
    this.#inner = inner;
  }

  /**
   * Get additional information about the module in question.
   *
   * @returns Module information for that module. `null` if the module could not be found.
   */
  getModuleInfo(moduleId: string): BindingModuleInfo | null {
    return this.#inner.getModuleInfo(moduleId) ?? null;
  }

  /**
   * Get all module ids in the current module graph.
   *
   * @returns An array of module ids.
   */
  getModuleIds(): string[] {
    return this.#inner.getModuleIds();
  }
}

export class DevEngine {
  #inner: BindingDevEngine;
  #cachedBuildFinishPromise: Promise<void> | null = null;
  #asyncRuntimeReleased = false;

  readonly moduleGraph: DevEngineModuleGraph;

  static async create(
    inputOptions: InputOptions,
    outputOptions: OutputOptions = {},
    devOptions: DevOptions = {},
  ): Promise<DevEngine> {
    inputOptions = await PluginDriver.callOptionsHook(inputOptions);
    const bundlerOptions = await createBundlerOptions(inputOptions, outputOptions, false);

    const userOnHmrUpdates = devOptions.onHmrUpdates;
    const bindingOnHmrUpdates: BindingDevOptions['onHmrUpdates'] = userOnHmrUpdates
      ? function (rawResult: BindingResult<[BindingClientHmrUpdate[], string[]]>) {
          const result = normalizeBindingResult(rawResult);
          if (result instanceof Error) {
            userOnHmrUpdates(result);
            return;
          }
          const [updates, changedFiles] = result;
          userOnHmrUpdates({
            updates,
            changedFiles,
          });
        }
      : undefined;

    const userOnOutput = devOptions.onOutput;
    const bindingOnOutput: BindingDevOptions['onOutput'] = userOnOutput
      ? function (rawResult) {
          const result = normalizeBindingResult(rawResult);
          if (result instanceof Error) {
            userOnOutput(result);
            return;
          }
          trackOutputExternalMemory(result.chunks, result.assets);
          userOnOutput(transformToRollupOutput(result));
        }
      : undefined;

    const userOnAdditionalAssets = devOptions.onAdditionalAssets;
    const bindingOnAdditionalAssets: BindingDevOptions['onAdditionalAssets'] =
      userOnAdditionalAssets
        ? function (output) {
            trackOutputExternalMemory(output.chunks, output.assets);
            userOnAdditionalAssets(transformToRollupOutput(output));
          }
        : undefined;

    const bindingDevOptions: BindingDevOptions = {
      onHmrUpdates: bindingOnHmrUpdates,
      onOutput: bindingOnOutput,
      onAdditionalAssets: bindingOnAdditionalAssets,
      rebuildStrategy: devOptions.rebuildStrategy
        ? devOptions.rebuildStrategy === 'always'
          ? BindingRebuildStrategy.Always
          : BindingRebuildStrategy.Never
        : undefined,
      watch: devOptions.watch && {
        enabled: devOptions.watch.enabled,
        skipWrite: devOptions.watch.skipWrite,
        watcher: devOptions.watch.watcher,
        include: normalizedStringOrRegex(devOptions.watch.include),
        exclude: normalizedStringOrRegex(devOptions.watch.exclude),
      },
      hotUpdate: devOptions.hotUpdate,
    };

    const inner = new BindingDevEngine(bundlerOptions, bindingDevOptions);

    startAsyncRuntime();

    return new DevEngine(inner);
  }

  private constructor(inner: BindingDevEngine) {
    this.#inner = inner;
    this.moduleGraph = new DevEngineModuleGraph(inner);
  }

  async run(): Promise<void> {
    await this.#inner.run();
  }

  async ensureCurrentBuildFinish(): Promise<void> {
    if (this.#cachedBuildFinishPromise) {
      return this.#cachedBuildFinishPromise;
    }
    const promise = this.#inner.ensureCurrentBuildFinish().then(() => {
      this.#cachedBuildFinishPromise = null;
    });
    this.#cachedBuildFinishPromise = promise;
    return promise;
  }

  async getBundleState(): Promise<BindingBundleState> {
    return this.#inner.getBundleState();
  }

  async ensureLatestBuildOutput(): Promise<void> {
    unwrapBindingResult(await this.#inner.ensureLatestBuildOutput());
  }

  triggerFullBuild(): void {
    this.#inner.triggerFullBuild();
  }

  /**
   * Client-connect signal (the clientId hello): creates the per-client session
   * with an empty ship map. Reconnects arrive as fresh clientIds.
   */
  async registerClient(clientId: string): Promise<void> {
    await this.#inner.registerClient(clientId);
  }

  /**
   * Delivery notification for the payload `filename`. Call it when the client
   * reports that it ran the payload (Vite appends a
   * `__rolldown_runtime__.payloadDelivered(filename)` statement to every patch
   * and lazy chunk). A completed HTTP response is not enough: the bytes may not
   * have evaluated yet. Records the payload's modules as shipped to that client.
   */
  async notifyPayloadDelivered(filename: string): Promise<void> {
    await this.#inner.notifyPayloadDelivered(filename);
  }

  async removeClient(clientId: string): Promise<void> {
    await this.#inner.removeClient(clientId);
  }

  async close(): Promise<void> {
    // Claim the release before the first await so a second `close` cannot release twice.
    const shouldRelease = !this.#asyncRuntimeReleased;
    this.#asyncRuntimeReleased = true;
    try {
      await this.#inner.close();
    } finally {
      if (shouldRelease) {
        shutdownAsyncRuntime();
      }
    }
  }

  /**
   * Compile a lazy entry module and return HMR-style patch code.
   *
   * This is called when a dynamically imported module is first requested at runtime.
   * The module was previously stubbed with a proxy, and now we need to compile the
   * actual module and its dependencies.
   *
   * @param moduleId - The absolute file path of the module to compile
   * @param clientId - The client ID requesting this compilation
   * @returns The compiled chunk: its code plus the filename whose delivery the
   * dev server reports via {@link notifyPayloadDelivered}
   * @throws The plugin's own error, since a lazy compile runs the full pipeline and is
   * where a user plugin most often throws
   */
  async compileEntry(moduleId: string, clientId: string): Promise<BindingLazyChunkOutput> {
    return unwrapBindingResult(await this.#inner.compileEntry(moduleId, clientId));
  }
}
