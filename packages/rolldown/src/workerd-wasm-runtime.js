// The workerd bundles resolve the deferred loader's `@napi-rs/wasm-runtime`
// import to this module (`guardWorkerdWasmBoundary` in `build.ts`): the same
// exports, with every instance created behind a trap guard.
// See internal-docs/workerd-managed-instance/implementation.md.
import { instantiateNapiModule as instantiate } from '@napi-rs/wasm-runtime';
import { guardInstantiateNapiModule } from './workerd-wasm-trap-guard';

export * from '@napi-rs/wasm-runtime';
export const instantiateNapiModule = guardInstantiateNapiModule(instantiate);
