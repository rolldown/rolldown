import { defineDevConfig } from '@rolldown/test-dev-server';

export default defineDevConfig({
  platform: 'browser',
  build: {
    input: {
      main: 'main.js',
    },
    platform: 'browser',
    treeshake: false,
    experimental: {
      // An `import()` loads a chunk of the full build, as TanStack Start does by default.
      devMode: { lazy: false },
    },
  },
});
