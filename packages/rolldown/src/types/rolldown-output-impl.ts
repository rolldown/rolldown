import type { BindingOutputs } from '../binding.cjs';
import { lazyProp } from '../decorators/lazy';
import { transformToRollupOutput } from '../utils/transform-to-rollup-output';
import type { OutputAssetImpl } from './output-asset-impl';
import type { OutputChunkImpl } from './output-chunk-impl';
import { PlainObjectLike } from './plain-object-like';
import type { RolldownOutput } from './rolldown-output';

export class RolldownOutputImpl extends PlainObjectLike implements RolldownOutput {
  declare mangleCache?: RolldownOutput['mangleCache'];
  // Undefined after `releaseBindings()`.
  private bindingOutputs: BindingOutputs | undefined;

  constructor(bindingOutputs: BindingOutputs) {
    super();
    this.bindingOutputs = bindingOutputs;
    if (bindingOutputs.mangleCache !== undefined) {
      this.mangleCache = bindingOutputs.mangleCache;
    }
  }

  @lazyProp
  get output(): RolldownOutput['output'] {
    if (this.bindingOutputs === undefined) {
      throw new Error('This output has already released its binding objects');
    }
    return transformToRollupOutput(this.bindingOutputs).output;
  }

  /**
   * @internal Cache every output field, then drop the binding wrappers, whose
   * methods keep the binding instance that made them alive.
   */
  releaseBindings(): void {
    for (const item of this.output) {
      (item as OutputChunkImpl | OutputAssetImpl).releaseBindings();
    }
    this.bindingOutputs = undefined;
  }
}
