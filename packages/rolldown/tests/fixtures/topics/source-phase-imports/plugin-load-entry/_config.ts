import { spawnSync } from 'node:child_process';
import path from 'node:path';
import { defineTest } from 'rolldown-tests';
import { expect } from 'vitest';

const MARKER = '?rolldown-source';

export default defineTest({
  config: {
    // `a.wasm?rolldown-source` is a user-defined entry, and `b.wasm?rolldown-source` is emitted.
    // A written marker is a normal query, but these ids equal the ids of the source modules of
    // `main.js`. The entries are created first, so the source calls get them: a known limit.
    input: ['./main.js', `./a.wasm${MARKER}`],
    plugins: [
      {
        name: 'load-source-entries',
        buildStart() {
          this.emitFile({ type: 'chunk', id: `./b.wasm${MARKER}` });
        },
        load(id) {
          if (id.endsWith(MARKER)) return 'console.log("cjs-loader"); module.exports = 42;';
        },
      },
    ],
  },
  afterTest: () => {
    // Both calls drop the source, so `main.js` loads neither entry (Principle 6). A call that stays
    // prints `cjs-loader`, and it can fail with `ReferenceError: __toESM is not defined`.
    const result = spawnSync(process.execPath, [path.join(import.meta.dirname, 'dist/main.js')], {
      encoding: 'utf8',
    });
    expect(result.stdout).toBe('main\n');
    expect(result.status).toBe(0);
  },
});
