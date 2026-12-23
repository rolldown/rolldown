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
      // Non-lazy: `lazy.js` is a plain dynamic chunk of the initial build, so a patch's
      // `import()` of it is a plain `import()`, not a lazy-compile request.
      devMode: { lazy: false },
    },
  },
});
