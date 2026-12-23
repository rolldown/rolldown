import { defineConfig } from 'rolldown';
import { cssChunkingPlugin } from './css-chunking-plugin.js';

export default defineConfig({
  input: './main.js',
  plugins: [cssChunkingPlugin()],
  output: { dir: 'dist', format: 'es' },
});
