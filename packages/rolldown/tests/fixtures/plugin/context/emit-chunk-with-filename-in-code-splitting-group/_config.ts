import type { OutputChunk } from 'rolldown';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const fileName = 'fixed-a.js';
const codeSplitting = {
  includeDependenciesRecursively: false,
  groups: [{ name: 'group', test: /[\\/][ab]\.js$/ }],
};
let referenceIds: string[];
let assetId: string;

export default defineTest({
  config: {
    input: 'main.js',
    preserveEntrySignatures: 'allow-extension',
    output: [
      {
        format: 'es',
        codeSplitting,
        chunkFileNames: '[name].js',
        assetFileNames: '[name][extname]',
      },
      { format: 'cjs', codeSplitting, assetFileNames: '[name][extname]' },
    ],
    plugins: [
      {
        name: 'test-plugin',
        buildStart() {
          referenceIds = [
            this.emitFile({
              type: 'chunk',
              id: './a.js',
              fileName,
              preserveSignature: 'allow-extension',
            }),
            this.emitFile({ type: 'chunk', id: './b.js', preserveSignature: 'allow-extension' }),
          ];
        },
        renderChunk(_, chunk) {
          if (chunk.name === 'main') {
            expect(this.getFileName(referenceIds[0])).toBe(fileName);
            assetId = this.emitFile({ type: 'asset', name: 'b.js', source: 'asset' });
          }
        },
        generateBundle(_, bundle) {
          // The optimizer keeps the facade of `a.js`, because `getFileName()` returns its `fileName`.
          // The facade re-exports `a` from the `group` chunk.
          // The optimizer removes the facade of `b.js`, and the `group` chunk provides `b`.
          const group = Object.values(bundle).find(
            (output): output is OutputChunk => output.type === 'chunk' && output.name === 'group',
          )!;
          expect(bundle[fileName]).toMatchObject({
            type: 'chunk',
            isEntry: true,
            exports: ['a'],
            imports: [group.fileName],
          });
          expect(group.exports).toEqual(expect.arrayContaining(['b']));
          expect(referenceIds.map((id) => this.getFileName(id))).toEqual([
            fileName,
            group.fileName,
          ]);
          expect(this.getFileName(assetId)).toBe('b.js');
          expect(bundle['b.js']).toMatchObject({ type: 'asset', source: 'asset' });
        },
      },
    ],
  },
});
