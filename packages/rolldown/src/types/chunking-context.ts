import type { BindingChunkingContext } from '../binding.cjs';
import type { PluginContextData } from '../plugin/plugin-context-data';
import { transformModuleInfo } from '../utils/transform-module-info';
import type { ModuleInfo } from './module-info';

export class ChunkingContextImpl {
  private moduleInfoCache: Map<string, ModuleInfo> | undefined = new Map();

  constructor(
    private context: BindingChunkingContext,
    private pluginContextData: PluginContextData,
  ) {}

  clearModuleInfoCache(): void {
    this.moduleInfoCache = undefined;
  }

  getModuleInfo(moduleId: string): ModuleInfo | null {
    const cached = this.moduleInfoCache?.get(moduleId);
    if (cached) {
      return cached;
    }
    const key = this.context.getModuleInfoKey(moduleId);
    if (key != null) {
      const option = this.pluginContextData.getModuleOption(moduleId);
      const info = transformModuleInfo(
        this.context,
        key,
        moduleId,
        option,
        this.pluginContextData.moduleSideEffectsOption,
        (id) => this.pluginContextData.warnWriteAfterBuildEnd(id),
      );
      this.moduleInfoCache?.set(moduleId, info);
      return info;
    }
    return null;
  }
}
