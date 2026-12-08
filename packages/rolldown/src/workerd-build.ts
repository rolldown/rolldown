// Inside workerd bundles `src/binding.cjs` is aliased to
// `src/binding-workerd-proxy.ts` (see `aliasWorkerdPipelineModules` in
// `build.ts`), so every binding call the pipeline makes goes to the instance
// entered here.
import * as bindingNamespace from './binding.cjs';
import { build as rolldownBuild } from './api/build';
import type { InputOptions } from './options/input-options';
import type { OutputOptions } from './options/output-options';
import { getLazyFields } from './types/plain-object-like';
import { RolldownOutputImpl } from './types/rolldown-output-impl';
import { minifySync, type MinifyOptions, type MinifyResult } from './utils/minify';
import { transformSync, type TransformOptions, type TransformResult } from './utils/transform';
import type { OutputAsset, OutputChunk, RolldownOutput } from './types/rolldown-output';
import { runOperation, type WorkerdRolldownInstance } from './workerd-managed-instance';

/** Where a workerd call runs. */
export interface WorkerdInstanceTarget {
  /**
   * A live instance created by `createInstance()`. The caller keeps ownership
   * and disposes it.
   */
  instance: WorkerdRolldownInstance;
}

export interface WorkerdBuildOptions extends InputOptions, WorkerdInstanceTarget {
  /** Output options for the in-memory `generate()` pass. */
  output?: OutputOptions;
}

export interface WorkerdTransformOptions extends TransformOptions, WorkerdInstanceTarget {}

export interface WorkerdMinifyOptions extends MinifyOptions, WorkerdInstanceTarget {}

/**
 * Read every lazy output field into plain data. The fields read from the instance, which can be
 * disposed before the result. The data is moved out of the binding objects first, so the Wasm
 * memory of the outputs is free when this returns, not when the GC collects those objects.
 */
function toPlainOutput(output: RolldownOutput): RolldownOutput {
  const result = output instanceof RolldownOutputImpl ? RolldownOutputImpl.take(output) : output;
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

async function runOn<T>(
  api: string,
  instance: WorkerdRolldownInstance | undefined,
  run: () => T | Promise<T>,
): Promise<T> {
  if (
    (bindingNamespace as { __isWorkerdBindingProxy?: unknown }).__isWorkerdBindingProxy !== true
  ) {
    throw new Error(
      `The workerd ${api}() API is only functional from the bundled @rolldown/workerd ` +
        'entry, where the binding is routed to managed instances. In Node.js, use the ' +
        'rolldown package instead.',
    );
  }
  return runOperation(instance, run);
}

/**
 * Bundle once, in memory, with the rollup-style options (`input`, `plugins`,
 * `output`, ...). Builds on the same instance may overlap; a build on another
 * instance rejects while one is active, so share one module-scope instance.
 */
export async function build(options: WorkerdBuildOptions): Promise<RolldownOutput> {
  const { instance, output = {}, ...inputOptions }: Partial<WorkerdBuildOptions> = options ?? {};
  return runOn('build', instance, async () => {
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
  const { instance, ...transformOptions }: Partial<WorkerdTransformOptions> = options ?? {};
  return runOn('transform', instance, () => transformSync(filename, sourceText, transformOptions));
}

/** Minify one file. */
export async function minify(
  filename: string,
  sourceText: string,
  options: WorkerdMinifyOptions,
): Promise<MinifyResult> {
  const { instance, ...minifyOptions }: Partial<WorkerdMinifyOptions> = options ?? {};
  return runOn('minify', instance, () => minifySync(filename, sourceText, minifyOptions));
}
