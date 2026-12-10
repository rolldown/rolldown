import { defineDevConfig } from '@rolldown/test-dev-server';

export default defineDevConfig({
  platform: 'browser',
  build: {
    input: {
      main: 'main.js',
    },
    platform: 'browser',
    output: {
      codeSplitting: {
        inlineChunks: { maxSize: 4096 },
      },
    },
  },
});
