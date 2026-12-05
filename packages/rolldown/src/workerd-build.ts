// Inside workerd bundles `src/binding.cjs` is aliased to
// `src/binding-workerd-proxy.ts` (see `aliasWorkerdPipelineModules` in
// `build.ts`), so every binding call the pipeline makes goes to the instance
// entered here.
import * as bindingNamespace from './binding.cjs';
import { build as rolldownBuild } from './api/build';
import type { InputOptions } from './options/input-options';
import type { OutputOptions } from './options/output-options';
import { getLazyFields } from './types/plain-object-like';
import { minifySync, type MinifyOptions, type MinifyResult } from './utils/minify';
import { transformSync, type TransformOptions, type TransformResult } from './utils/transform';
import type { OutputAsset, OutputChunk, RolldownOutput } from './types/rolldown-output';
import {
  createInstance,
  disposePrivateInstance,
  enterInstance,
  exitInstance,
  type WorkerdRolldownInstance,
} from './workerd-managed-instance';

export interface WorkerdBuildOptions extends InputOptions {
  /**
   * A live instance created by `createInstance()`. The caller keeps ownership
   * and disposes it. Pass exactly one of `instance` or `wasmModule`.
   */
  instance?: WorkerdRolldownInstance;
  /**
   * A precompiled threadless Rolldown Wasm module (for workerd: imported under
   * a `CompiledWasm` rule, e.g. `import mod from '@rolldown/browser/workerd/wasm'`).
   * `build()` creates a private instance and disposes it before returning.
   * Pass exactly one of `instance` or `wasmModule`.
   */
  wasmModule?: WebAssembly.Module | PromiseLike<WebAssembly.Module>;
  /** Output options for the in-memory `generate()` pass. */
  output?: OutputOptions;
}

/** Where a workerd call runs: pass exactly one of `instance` or `wasmModule`. */
export interface WorkerdInstanceTarget {
  instance?: WorkerdRolldownInstance;
  wasmModule?: WebAssembly.Module | PromiseLike<WebAssembly.Module>;
}

export interface WorkerdTransformOptions extends TransformOptions, WorkerdInstanceTarget {}

export interface WorkerdMinifyOptions extends MinifyOptions, WorkerdInstanceTarget {}

/**
 * Read every lazy output field into plain data. The fields read from the instance, which can be
 * disposed before the result, and the wrappers behind them keep its memory alive.
 */
function toPlainOutput(result: RolldownOutput): RolldownOutput {
  const plain = { output: result.output.map(toPlainOutputItem) } as RolldownOutput;
  if (result.mangleCache !== undefined) plain.mangleCache = result.mangleCache;
  return plain;
}

function toPlainOutputItem(item: OutputChunk | OutputAsset): OutputChunk | OutputAsset {
  const plain: Record<string, unknown> = { type: item.type };
  for (const field of getLazyFields(item)) {
    plain[field] = item[field as keyof typeof item];
  }
  if (item.type === 'chunk') {
    plain.modules = Object.fromEntries(
      Object.entries(item.modules).map(([id, module]) => [id, { ...module }]),
    );
  }
  return plain as unknown as OutputChunk | OutputAsset;
}

async function runOn<T>(instance: WorkerdRolldownInstance, run: () => T | Promise<T>): Promise<T> {
  enterInstance(instance);
  try {
    return await run();
  } finally {
    exitInstance(instance);
  }
}

/**
 * Record a failed private dispose on the build error without throwing, so the
 * build error is always what `build()` rejects with. The disposal error becomes
 * `cause`; a cause the error already has is kept beside it in an
 * AggregateError. A thrown value that is not an object, or whose `cause` cannot
 * be read or can be neither assigned nor redefined, drops the disposal error.
 * See internal-docs/workerd-managed-instance/implementation.md (invariant 6).
 */
function attachDisposeError(error: unknown, disposeError: unknown): void {
  if (Object(error) !== error) return;
  const target = error as { cause?: unknown };
  try {
    const value =
      target.cause === undefined
        ? disposeError
        : new AggregateError(
            [target.cause, disposeError],
            'Disposing the private workerd Rolldown instance also failed',
          );
    let assigned = false;
    try {
      assigned = Reflect.set(target, 'cause', value);
    } catch {}
    if (!assigned) {
      Object.defineProperty(target, 'cause', {
        value,
        writable: true,
        configurable: true,
        enumerable: false,
      });
    }
  } catch {}
}

/**
 * Run `run` on `target.instance`, or on a private instance made from `target.wasmModule` and disposed
 * before returning.
 */
async function onInstance<T>(
  api: string,
  target: WorkerdInstanceTarget,
  run: () => T | Promise<T>,
): Promise<T> {
  const { instance, wasmModule } = target;
  if ((instance === undefined) === (wasmModule === undefined)) {
    throw new TypeError(`Pass exactly one of \`instance\` or \`wasmModule\` to ${api}()`);
  }
  if (
    (bindingNamespace as { __isWorkerdBindingProxy?: unknown }).__isWorkerdBindingProxy !== true
  ) {
    throw new Error(
      `The workerd ${api}() API is only functional from the bundled @rolldown/browser/workerd ` +
        'entry, where the binding is routed to managed instances. In Node.js or the browser, ' +
        'use the rolldown / @rolldown/browser package APIs instead.',
    );
  }
  // No await before entering: a `dispose()` made right after this call is
  // refused instead of starting first.
  if (instance !== undefined) return runOn(instance, run);
  const owned = await createInstance(wasmModule!);
  let result: T;
  try {
    result = await runOn(owned, run);
  } catch (error) {
    await disposePrivateInstance(owned).catch((disposeError: unknown) =>
      attachDisposeError(error, disposeError),
    );
    throw error;
  }
  await disposePrivateInstance(owned);
  return result;
}

/**
 * Bundle once, in memory, with the rollup-style options (`input`, `plugins`,
 * `output`, ...). Builds on the same instance may overlap; a build on another
 * instance rejects while one is active, so share one module-scope instance.
 */
export async function build(options: WorkerdBuildOptions): Promise<RolldownOutput> {
  const { instance, wasmModule, output = {}, ...inputOptions } = options ?? {};
  return onInstance('build', { instance, wasmModule }, async () => {
    try {
      return toPlainOutput(await rolldownBuild({ ...inputOptions, output, write: false }));
    } finally {
      await afterPendingFinalizers();
    }
  });
}

/**
 * emnapi releases a threadsafe function's references (the plugin hooks, and through
 * them the build's plugin context data) in a `setImmediate` task. workerd drops a task
 * still pending when the request returns, so without this wait each build would keep
 * those references for the life of the isolate.
 */
function afterPendingFinalizers(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

/**
 * Transform one file (TypeScript, JSX, syntax lowering, `define`, ...), like esbuild's
 * `transform`. Nothing is read from disk: pass `tsconfig` as inline options when needed.
 */
export async function transform(
  filename: string,
  sourceText: string,
  options: WorkerdTransformOptions,
): Promise<TransformResult> {
  const { instance, wasmModule, ...transformOptions } = options ?? {};
  return onInstance('transform', { instance, wasmModule }, () =>
    transformSync(filename, sourceText, transformOptions),
  );
}

/** Minify one file. */
export async function minify(
  filename: string,
  sourceText: string,
  options: WorkerdMinifyOptions,
): Promise<MinifyResult> {
  const { instance, wasmModule, ...minifyOptions } = options ?? {};
  return onInstance('minify', { instance, wasmModule }, () =>
    minifySync(filename, sourceText, minifyOptions),
  );
}
