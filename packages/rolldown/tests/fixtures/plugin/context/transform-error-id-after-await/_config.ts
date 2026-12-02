import path from 'node:path';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

// `this.error` in a transform hook reports the module of its own call, also when another
// transform call of the plugin runs at the same time.

const tick = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

export default defineTest({
  config: {
    input: 'main.js',
    plugins: [
      {
        name: 'transform-error-id',
        async transform(_code, id) {
          if (id.endsWith('a.js')) {
            await tick(50);
          }
          if (id.endsWith('b.js')) {
            await tick(10);
            this.error('b failed');
          }
        },
      },
    ],
  },
  catchError(err: any) {
    const [error] = err.errors;
    expect(error.message).toContain('b failed');
    expect(error.plugin).toBe('transform-error-id');
    expect(error.hook).toBe('transform');
    expect(path.basename(error.id)).toBe('b.js');
  },
});
