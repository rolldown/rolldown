import type { BindingPluginContext } from '../binding.cjs';
import type { BindingifyPluginArgs } from './bindingify-plugin';
import { PluginContextImpl } from './plugin-context';

export class LoadPluginContextImpl extends PluginContextImpl {
  constructor(
    args: BindingifyPluginArgs,
    context: BindingPluginContext,
    private moduleIdx: number,
    moduleId: string,
  ) {
    super(args, context, moduleId);
  }

  public addWatchFile(id: string): void {
    // Also a dependency of the module, for HMR.
    this.nativeContext.addModuleWatchFile(this.moduleIdx, id);
  }
}
