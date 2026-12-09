import * as binding from './binding.cjs';
import type { BindingRuntimeCapabilities } from './binding.cjs';

// Workflow support of the loaded artifact; see "Workflow gating" in
// internal-docs/async-runtime/implementation.md.
export interface RuntimeSupport {
  dev: boolean;
  watch: boolean;
}

export type RuntimeFeature = keyof RuntimeSupport;

const FEATURE_NAMES: Record<RuntimeFeature, string> = {
  dev: 'dev()',
  watch: 'watch()',
};

export class UnsupportedRuntimeFeatureError extends Error {
  readonly code = 'ERR_ROLLDOWN_UNSUPPORTED_RUNTIME_FEATURE';
  readonly feature: RuntimeFeature;
  readonly runtime: BindingRuntimeCapabilities;

  constructor(feature: RuntimeFeature) {
    const runtime = binding.getRuntimeCapabilities();
    // On wasi-threads only `ROLLDOWN_RUNTIME` selects CurrentThread.
    const alternative =
      runtime.target === 'wasi-threads'
        ? 'Unset ROLLDOWN_RUNTIME (for example ROLLDOWN_RUNTIME=single) ' +
          'to use the default MultiThread runtime.'
        : 'Use a MultiThread runtime.';
    super(
      `${FEATURE_NAMES[feature]} is not supported by Rolldown's ${runtime.flavor} runtime ` +
        `on the ${runtime.target} target. ${alternative}`,
    );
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
  };
}

export function assertRuntimeFeature(feature: RuntimeFeature): void {
  if (!getRuntimeSupport()[feature]) {
    throw new UnsupportedRuntimeFeatureError(feature);
  }
}
