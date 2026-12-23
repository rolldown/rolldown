import {
  BindingBundler,
  shutdownAsyncRuntime,
  startAsyncRuntime,
  trackOutputExternalMemory,
} from '../../binding.cjs';
import type { InputOptions } from '../../options/input-options';
import type { OutputOptions } from '../../options/output-options';
import { logOptionWarnings } from '../../plugin/plugin-driver';
import type { HasProperty, TypeAssert } from '../../types/assert';
import type { RolldownOutput } from '../../types/rolldown-output';
import { RolldownOutputImpl } from '../../types/rolldown-output-impl';
import { createBundlerOptions } from '../../utils/create-bundler-option';
import { unwrapBindingResult } from '../../utils/error';
import { noop } from '../../utils/misc';
import { validateOption } from '../../utils/validator';
// oxlint-disable-next-line no-unused-vars -- this is used in JSDoc links
import type { rolldown } from './index';
// oxlint-disable-next-line no-unused-vars -- this is used in JSDoc links
import type { BundleError } from '../../utils/error';

// @ts-expect-error TS2540: the polyfill of `asyncDispose`.
Symbol.asyncDispose ??= Symbol('Symbol.asyncDispose');

/**
 * The bundle object returned by {@linkcode rolldown} function.
 *
 * @category Programmatic APIs
 */
export class RolldownBuild {
  #inputOptions: InputOptions;
  #bundler: BindingBundler;
  #buildFailed = false;
  #closing?: Promise<void>;

  /** @hidden should not be used directly */
  constructor(inputOptions: InputOptions) {
    this.#inputOptions = inputOptions;
    this.#bundler = new BindingBundler();
    startAsyncRuntime();
  }

  /**
   * Whether the bundle has been closed.
   *
   * If the bundle is closed, calling other methods will throw an error.
   */
  get closed(): boolean {
    return this.#bundler.closed;
  }

  /**
   * Generate bundles in-memory.
   *
   * If you directly want to write bundles to disk, use the {@linkcode write} method instead.
   *
   * @param outputOptions The output options.
   * @returns The generated bundle.
   * @throws {@linkcode BundleError} When an error occurs during the build.
   */
  async generate(outputOptions: OutputOptions = {}): Promise<RolldownOutput> {
    return this.#buildWithFailureTracking(false, outputOptions);
  }

  /**
   * Generate and write bundles to disk.
   *
   * If you want to generate bundles in-memory, use the {@linkcode generate} method instead.
   *
   * @param outputOptions The output options.
   * @returns The generated bundle.
   * @throws {@linkcode BundleError} When an error occurs during the build.
   */
  async write(outputOptions: OutputOptions = {}): Promise<RolldownOutput> {
    if (import.meta.workerdBuild) {
      throw new Error(
        '@rolldown/workerd cannot write files because it has no file system. ' +
          'Use `generate()`, or `build()` with `write: false`',
      );
    }
    return this.#buildWithFailureTracking(true, outputOptions);
  }

  /**
   * Close the bundle and free resources.
   *
   * If building an output with `generate()` or `write()` fails, `close()` suppresses cleanup
   * errors so that the original error can propagate through the caller's `finally` block.
   *
   * This method should be called even if the {@linkcode generate} method
   * or the {@linkcode write} method threw an error. It should be called
   * even if neither of the methods are called.
   *
   * This method is called automatically when using `using` syntax.
   *
   * @example
   * ```js
   * import { rolldown } from 'rolldown';
   *
   * {
   *   using bundle = await rolldown({ input: 'src/main.js' });
   *   const output = await bundle.generate({ format: 'esm' });
   *   console.log(output);
   *   // bundle.close() is called automatically here
   * }
   * ```
   */
  async close(): Promise<void> {
    // The first call runs native cleanup and releases the async runtime. It suppresses native
    // cleanup errors after a failed build. Repeated calls wait for it and resolve.
    // See internal-docs/rust-classic-bundler/implementation.md ("Close Mechanism").
    if (this.#closing) {
      await this.#closing.catch(noop);
      return;
    }
    this.#closing = this.#close();
    await this.#closing;
  }

  async #close(): Promise<void> {
    try {
      // `BindingBundler.close` spawns onto the runtime, so release only after it settles.
      await this.#bundler.close();
    } catch (error) {
      if (!this.#buildFailed) throw error;
    } finally {
      shutdownAsyncRuntime();
    }
  }

  /** @hidden documented in close method */
  async [Symbol.asyncDispose](): Promise<void> {
    await this.close();
  }

  // TODO(shulaoda)
  // The `watchFiles` method returns a promise, but Rollup does not.
  // Converting it to a synchronous API might cause a deadlock if the user calls `write` and `watchFiles` simultaneously.
  /**
   * @experimental
   * @hidden not ready for public usage yet
   */
  get watchFiles(): Promise<string[]> {
    return Promise.resolve(this.#bundler.getWatchFiles());
  }

  async #buildWithFailureTracking(
    isWrite: boolean,
    outputOptions: OutputOptions,
  ): Promise<RolldownOutput> {
    // A call after `close()` is only refused, so it must not suppress an error of that `close()`.
    const closed = this.closed;
    try {
      return await this.#build(isWrite, outputOptions);
    } catch (error) {
      if (!closed) this.#buildFailed = true;
      throw error;
    }
  }

  async #build(isWrite: boolean, outputOptions: OutputOptions): Promise<RolldownOutput> {
    await logOptionWarnings(this.#inputOptions, validateOption('output', outputOptions));
    const bundlerOptions = await createBundlerOptions(
      this.#inputOptions,
      outputOptions,
      /* watchMode */ false,
      /* measureTimings */ true,
    );
    const output = isWrite
      ? await this.#bundler.write(bundlerOptions)
      : await this.#bundler.generate(bundlerOptions);
    const bindingOutputs = unwrapBindingResult(output);
    trackOutputExternalMemory(bindingOutputs.chunks, bindingOutputs.assets);
    return new RolldownOutputImpl(bindingOutputs);
  }
}

function _assert() {
  type _ = TypeAssert<HasProperty<RolldownBuild, 'generate' | 'write'>>;
}
