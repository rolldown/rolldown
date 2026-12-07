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

const FEATURE_ALTERNATIVES: Record<RuntimeFeature, string> = {
  dev: 'Use a MultiThread runtime.',
  watch: 'Use one-shot builds on WASI or run watch mode with a native binding.',
};

export class UnsupportedRuntimeFeatureError extends Error {
  readonly code = 'ERR_ROLLDOWN_UNSUPPORTED_RUNTIME_FEATURE';
  readonly feature: RuntimeFeature;
  readonly runtime: BindingRuntimeCapabilities;

  constructor(feature: RuntimeFeature) {
    const runtime = binding.getRuntimeCapabilities();
    super(
      `${FEATURE_NAMES[feature]} is not supported by Rolldown's ${runtime.flavor} runtime ` +
        `on the ${runtime.target} target. ${FEATURE_ALTERNATIVES[feature]}`,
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
