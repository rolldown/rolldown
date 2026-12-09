import { stripVTControlCharacters } from 'node:util';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

// The plugin of `plugin-load-virtual`, but its `load` hook knows only the id that `resolveId` gives.
// So no plugin loads the source module `\0foo.wasm?phase=source`. The builtin loader cannot read a virtual
// module from disk, so the build fails at the import.
export default defineTest({
  config: {
    plugins: [
      {
        name: 'virtual-wasm',
        resolveId(source) {
          if (source === 'foo.wasm') {
            return '\0foo.wasm';
          }
        },
        load(id) {
          if (id === '\0foo.wasm') {
            return 'export default "evaluation";';
          }
        },
      },
    ],
  },
  afterTest() {
    throw new Error('The build must fail.');
  },
  catchError(e: any) {
    for (const error of e.errors) {
      error.message = stripVTControlCharacters(error.message);
    }
    expect(e.errors).toEqual([
      expect.objectContaining({
        kind: 'UNLOADABLE_DEPENDENCY',
        message: expect.stringContaining('Could not load \\0foo.wasm?phase=source'),
      }),
    ]);
  },
});
