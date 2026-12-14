import type { BindingPluginContext, BindingTransformPluginContext } from '../binding.cjs';
import type { RolldownMagicString } from '../binding-magic-string';
import { type LoggingFunctionWithPosition, normalizeLog } from '../log/log-handler';
import type { RolldownError } from '../log/logging';
import { augmentCodeLocation, error, logPluginError } from '../log/logs';
import type { Extends, TypeAssert } from '../types/assert';
import type { SourceMap } from '../types/rolldown-output';
import { type PluginContext, PluginContextImpl } from './plugin-context';
import type { BindingifyPluginArgs } from './bindingify-plugin';
// oxlint-disable-next-line no-unused-vars -- this is used in JSDoc links
import type { RolldownLog } from '../log/logging';

/** @category Plugin APIs */
export interface TransformPluginContext extends PluginContext {
  /**
   * Same as {@linkcode PluginContext.debug}, but a `position` param can be supplied.
   *
   * @inlineType LoggingFunctionWithPosition
   * @group Logging Methods
   */
  debug: LoggingFunctionWithPosition;
  /**
   * Same as {@linkcode PluginContext.info}, but a `position` param can be supplied.
   *
   * @inlineType LoggingFunctionWithPosition
   * @group Logging Methods
   */
  info: LoggingFunctionWithPosition;
  /**
   * Same as {@linkcode PluginContext.warn}, but a `position` param can be supplied.
   *
   * @inlineType LoggingFunctionWithPosition
   * @group Logging Methods
   */
  warn: LoggingFunctionWithPosition;
  /**
   * Same as {@linkcode PluginContext.error}, but the `id` of the current module will
   * also be added and a `position` param can be supplied.
   */
  error(
    e: RolldownError | string,
    /**
     * A character index or file location which will be used to augment the log with
     * {@linkcode RolldownLog.pos | pos}, {@linkcode RolldownLog.loc | loc} and
     * {@linkcode RolldownLog.frame | frame}.
     */
    pos?: number | { column: number; line: number },
  ): never;
  /**
   * Get the combined source maps of all previous plugins.
   */
  getCombinedSourcemap(): SourceMap;
}

export class TransformPluginContextImpl extends PluginContextImpl {
  constructor(
    args: BindingifyPluginArgs,
    private inner: BindingTransformPluginContext,
    private moduleId: string,
    private moduleSource: string,
  ) {
    super(args, args.pluginContextData.persistentCache ? inner.inner() : undefined, moduleId);
    this.debug = withModule(this.debug, moduleSource, moduleId);
    this.warn = withModule(this.warn, moduleSource, moduleId);
    this.info = withModule(this.info, moduleSource, moduleId);
  }

  /** Created when a method first needs it, as most hook calls never do. */
  get nativeContext(): BindingPluginContext {
    return (this.context ??= this.inner.inner());
  }

  error(e: RolldownError | string, pos?: number | { column: number; line: number }): never {
    if (typeof e === 'string') e = { message: e };
    if (pos != null) augmentCodeLocation(e, pos, this.moduleSource, this.moduleId);
    e.id = this.moduleId;
    e.hook = 'transform';
    return error(logPluginError(normalizeLog(e), this.pluginName));
  }

  public getCombinedSourcemap(): SourceMap {
    return JSON.parse(this.inner.getCombinedSourcemap());
  }

  public addWatchFile(id: string): void {
    this.inner.addWatchFile(id);
  }

  public sendMagicString(s: RolldownMagicString): string | null {
    return this.inner.sendMagicString(s);
  }
}

/** A log function of a transform hook call, which adds the module and the position. */
function withModule(
  handler: LoggingFunctionWithPosition,
  moduleSource: string,
  moduleId: string,
): LoggingFunctionWithPosition {
  return (log, pos) => {
    log = normalizeLog(log);
    if (pos != null) augmentCodeLocation(log, pos, moduleSource, moduleId);
    log.id = moduleId;
    log.hook = 'transform';
    handler(log);
  };
}

function _assert() {
  // adding implements to class disallows extending PluginContext by declaration merging
  // instead check that TransformPluginContextImpl is assignable to TransformPluginContext here
  type _ = TypeAssert<Extends<TransformPluginContextImpl, TransformPluginContext>>;
}
