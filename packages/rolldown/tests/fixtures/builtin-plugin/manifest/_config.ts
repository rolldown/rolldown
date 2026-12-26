import path from 'node:path';
import { defineTest } from 'rolldown-tests';
import { viteManifestPlugin } from 'rolldown/experimental';

export default defineTest({
  config: {
    output: {
      chunkFileNames: '[name].js',
      assetFileNames: '[name][extname]',
    },
    plugins: [
      viteManifestPlugin({
        root: path.resolve(import.meta.dirname),
        outPath: 'manifest.json',
        cssEntries: () => Object.fromEntries(new Map().entries()),
      }),
      {
        name: 'test',
        buildStart() {
          this.emitFile({
            type: 'asset',
            name: 'asset.txt',
            source: 'hello world',
            originalFileName: 'asset.txt',
          });
          // The same content is emitted as one asset with two original file names.
          for (const name of ['same-a.txt', 'same-b.txt']) {
            this.emitFile({ type: 'asset', name, source: 'same content', originalFileName: name });
          }
        },
      },
    ],
  },
  async afterTest(_output, { expect }) {
    // @ts-ignore
    const manifest = await import('./dist/manifest.json');
    await expect(manifest.default).toMatchFileSnapshot(
      path.resolve(import.meta.dirname, 'manifest.json.snap'),
    );
  },
});
