import type { BindingOutputs } from '../binding.cjs';
import { lazyProp } from '../decorators/lazy';
import { takeOutputs } from '../utils/plain-output-data';
import { transformToRollupOutput } from '../utils/transform-to-rollup-output';
import { PlainObjectLike } from './plain-object-like';
import type { RolldownOutput } from './rolldown-output';

export class RolldownOutputImpl extends PlainObjectLike implements RolldownOutput {
  declare mangleCache?: RolldownOutput['mangleCache'];

  constructor(private bindingOutputs: BindingOutputs) {
    super();
    if (bindingOutputs.mangleCache !== undefined) {
      this.mangleCache = bindingOutputs.mangleCache;
    }
  }

  @lazyProp
  get output(): RolldownOutput['output'] {
    return transformToRollupOutput(this.bindingOutputs).output;
  }

  /**
   * @internal `output` with its data moved out of the binding objects (see `takeOutputs`), for a
   * caller that reads every field now. `output` cannot be read after this.
   */
  static take(output: RolldownOutputImpl): RolldownOutput {
    return transformToRollupOutput(takeOutputs(output.bindingOutputs));
  }
}
