import type { BindingRenderedChunk } from '../binding.cjs';
import type { RenderedModule } from '../types/rolldown-output';

/** The binding calls that read the modules of a chunk, by their index in `getModuleKeys()`. */
export type ChunkModulesAccess = Pick<
  BindingRenderedChunk,
  'getModuleKeys' | 'getModuleCode' | 'getModuleRenderedLength' | 'getModuleRenderedExports'
>;

export function transformToRenderedModule(
  chunk: ChunkModulesAccess,
  index: number,
): RenderedModule {
  return {
    get code() {
      return chunk.getModuleCode(index);
    },
    get renderedLength() {
      return chunk.getModuleRenderedLength(index);
    },
    get renderedExports() {
      return chunk.getModuleRenderedExports(index);
    },
  };
}
