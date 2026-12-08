import type { BindingRenderedChunk } from '../binding.cjs';
import type { RenderedModule } from '../types/rolldown-output';

/** The binding calls that read the modules of a chunk, by their index in `getModuleKeys()`. */
export type ChunkModulesAccess = Pick<
  BindingRenderedChunk,
  'getModuleKeys' | 'getModuleCode' | 'getModuleRenderedLength' | 'getModuleRenderedExports'
>;

/** Each field is read when it is first read and keeps that value. */
export function transformToRenderedModule(
  chunk: ChunkModulesAccess,
  index: number,
): RenderedModule {
  let code: string | null | undefined;
  let renderedLength: number | undefined;
  let renderedExports: string[] | undefined;
  return {
    get code() {
      return code === undefined ? (code = chunk.getModuleCode(index)) : code;
    },
    get renderedLength() {
      return (renderedLength ??= chunk.getModuleRenderedLength(index));
    },
    get renderedExports() {
      return (renderedExports ??= chunk.getModuleRenderedExports(index));
    },
  };
}
