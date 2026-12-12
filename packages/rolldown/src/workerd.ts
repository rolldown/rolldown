// The `@rolldown/workerd` entry: Rolldown on the single-thread Emscripten
// binding, for workerd (Cloudflare Workers) and web pages without
// cross-origin isolation. See internal-docs/workerd-managed-instance/implementation.md.
export {
  createInstance,
  type WorkerdInstanceOptions,
  type WorkerdModuleInput,
  type WorkerdRolldownInstance,
} from './workerd-managed-instance';
export {
  build,
  minify,
  transform,
  type WorkerdBuildOptions,
  type WorkerdInstanceTarget,
  type WorkerdMinifyOptions,
  type WorkerdTransformOptions,
} from './workerd-build';
export type { MinifyResult } from './utils/minify';
export type { TransformResult } from './utils/transform';
export type { InputOptions } from './options/input-options';
export type { OutputOptions } from './options/output-options';
export type { RolldownOutput, OutputChunk, OutputAsset } from './types/rolldown-output';
export type { BundleError } from './utils/error';
export type { Plugin, RolldownPlugin } from './plugin';
