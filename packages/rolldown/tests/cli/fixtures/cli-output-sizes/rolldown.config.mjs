import { unlinkSync } from 'node:fs';

export default {
  input: 'entry',
  output: { dir: 'dist' },
  plugins: [
    {
      name: 'output-sizes',
      resolveId: (id) => id,
      load: () => 'export default 1',
      generateBundle(_options, bundle) {
        bundle['entry.js'].code = '//' + '字'.repeat(1000) + '\n';
        this.emitFile({ type: 'asset', fileName: 'text.txt', source: 'é'.repeat(1000) });
        this.emitFile({ type: 'asset', fileName: 'bytes.bin', source: new Uint8Array(1234) });
      },
      writeBundle() {
        // The size listing describes the returned bundle even when a plugin removes a file.
        unlinkSync(new URL('./dist/text.txt', import.meta.url));
      },
    },
  ],
};
