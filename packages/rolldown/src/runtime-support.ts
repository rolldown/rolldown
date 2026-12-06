import * as binding from './binding.cjs';
import type { BindingRuntimeCapabilities } from './binding.cjs';

// Workflow support of the loaded artifact; see "Workflow gating" in
// internal-docs/async-runtime/implementation.md.
export interface RuntimeSupport {
  dev: boolean;
  watch: boolean;
  /** Whether the loaded binding is the threadless WASI flavor (`wasm32-wasip1`). */
  threadlessWasi: boolean;
}

export type RuntimeFeature = keyof RuntimeSupport;

const FEATURE_NAMES: Record<RuntimeFeature, string> = {
  dev: 'dev()',
  watch: 'watch()',
  threadlessWasi: 'threadless WASI compatibility',
};

const FEATURE_ALTERNATIVES: Record<RuntimeFeature, string> = {
  dev: 'Use a MultiThread runtime.',
  watch: 'Use one-shot builds on WASI or run watch mode with a native binding.',
  threadlessWasi: 'Use the threadless WASI artifact.',
};

export class UnsupportedRuntimeFeatureError extends Error {
  readonly code = 'ERR_ROLLDOWN_UNSUPPORTED_RUNTIME_FEATURE';
  readonly feature: RuntimeFeature;
  readonly runtime: BindingRuntimeCapabilities;

  constructor(feature: RuntimeFeature) {
    const runtime = binding.getRuntimeCapabilities();
    const runtimeDescription = `Rolldown's ${runtime.flavor} runtime on the ${runtime.target} target`;
    const message = getRuntimeSupport()[feature]
      ? `${FEATURE_NAMES[feature]} is supported by ${runtimeDescription}. ` +
        `UnsupportedRuntimeFeatureError was constructed for an available feature.`
      : `${FEATURE_NAMES[feature]} is not supported by ${runtimeDescription}. ` +
        FEATURE_ALTERNATIVES[feature];
    super(message);
    this.name = 'UnsupportedRuntimeFeatureError';
    this.feature = feature;
    this.runtime = runtime;
  }
}

/**
 * Report the stable, user-facing workflow support of the loaded artifact.
 *
 * This intentionally sits above low-level scheduler capabilities.
 */
export function getRuntimeSupport(): RuntimeSupport {
  const runtime = binding.getRuntimeCapabilities();
  return {
    dev: runtime.devSupported,
    watch: runtime.watchSupported,
    threadlessWasi: runtime.target === 'wasi' && !runtime.threads,
  };
}

export function assertRuntimeFeature(feature: RuntimeFeature): void {
  if (!getRuntimeSupport()[feature]) {
    throw new UnsupportedRuntimeFeatureError(feature);
  }
}
