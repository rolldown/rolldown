import type { BindingChunkingContext } from '../binding.cjs';
import type { PluginContextData } from '../plugin/plugin-context-data';
import { shouldEagerlyFreeOutputs } from '../utils/threadless-free';
import {
  type ModuleSideEffectsAccess,
  snapshotModuleInfo,
  transformModuleInfo,
} from '../utils/transform-module-info';
import type { ModuleInfo } from './module-info';

export class ChunkingContextImpl {
  // Everything this context writes after construction, in one cell: a
  // classifier may `Object.freeze` the context it receives, and freezing is
  // shallow. `binding` is empty after `releaseBinding()`; `moduleInfoCache`
  // after `clearModuleInfoCache()`.
  private readonly state: {
    binding: BindingChunkingContext | undefined;
    moduleInfoCache: Map<string, ModuleInfo> | undefined;
  };

  private readonly moduleSideEffectsAccess: ModuleSideEffectsAccess = {
    getModuleSideEffects: (id, callOption) => this.binding().getModuleSideEffects(id, callOption),
    setModuleSideEffects: (id, value, callOption) =>
      this.binding().setModuleSideEffects(id, value, callOption),
  };

  constructor(
    context: BindingChunkingContext,
    private pluginContextData: PluginContextData,
  ) {
    this.state = { binding: context, moduleInfoCache: new Map() };
  }

  // A TS-private method, not `#private`, as in `PluginContextImpl`: a context
  // reached through a Proxy or a derived object must keep working.
  private binding(): BindingChunkingContext {
    const context = this.state.binding;
    if (context === undefined) {
      throw new Error('This chunking context has already released its binding object');
    }
    return context;
  }

  /**
   * Adopts the fresh box of a new `name` batch (see `getChunkingContext` in
   * `bindingify-output-options.ts`). The cache holds plain values, so it
   * survives the swap.
   */
  useBindingContext(context: BindingChunkingContext): void {
    this.state.binding = context;
  }

  clearModuleInfoCache(): void {
    this.state.moduleInfoCache = undefined;
  }

  /**
   * Drop the binding wrapper at the build's terminal release (see
   * `PluginContextData.retainContextBox`): its methods keep the binding
   * instance that made it alive, so a context a classifier keeps would keep
   * that instance's memory too. Module infos already handed out stay readable.
   */
  releaseBinding(): void {
    this.state.binding = undefined;
  }

  getModuleInfo(moduleId: string): ModuleInfo | null {
    const cached = this.state.moduleInfoCache?.get(moduleId);
    if (cached) {
      return cached;
    }
    const bindingInfo = this.binding().getModuleInfo(moduleId);
    if (bindingInfo) {
      const option = this.pluginContextData.getModuleOption(moduleId);
      const warnWriteAfterBuildEnd = (id: string) =>
        this.pluginContextData.warnWriteAfterBuildEnd(id);
      // Each call mints a box holding the module's full source; a threadless
      // WASI host may never run GC finalizers, so hand out a snapshot and
      // release the box.
      const info = shouldEagerlyFreeOutputs()
        ? snapshotModuleInfo(
            bindingInfo,
            option,
            this.moduleSideEffectsAccess,
            this.pluginContextData.moduleSideEffectsOption,
            warnWriteAfterBuildEnd,
          )
        : transformModuleInfo(
            bindingInfo,
            option,
            this.moduleSideEffectsAccess,
            this.pluginContextData.moduleSideEffectsOption,
            warnWriteAfterBuildEnd,
          );
      this.state.moduleInfoCache?.set(moduleId, info);
      return info;
    }
    return null;
  }
}
