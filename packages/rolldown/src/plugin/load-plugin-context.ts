import type { BindingLoadPluginContext, BindingPluginContext } from '../binding.cjs';
import type { BindingifyPluginArgs } from './bindingify-plugin';
import { PluginContextImpl } from './plugin-context';

export class LoadPluginContextImpl extends PluginContextImpl {
  constructor(
    args: BindingifyPluginArgs,
    private inner: BindingLoadPluginContext,
    moduleId: string,
  ) {
    super(args, args.pluginContextData.persistentCache ? inner.inner() : undefined, moduleId);
  }

  /** Created when a method first needs it, as most hook calls never do. */
  get nativeContext(): BindingPluginContext {
    return (this.context ??= this.inner.inner());
  }

  public addWatchFile(id: string): void {
    // Use the inner context's addWatchFile which tracks dependencies for HMR
    this.inner.addWatchFile(id);
  }
}
