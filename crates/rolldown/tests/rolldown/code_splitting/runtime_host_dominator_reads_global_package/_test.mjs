import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';

// In the source, `r1.js` runs `p0.js`, which sets `ready`, before the `p2` package, so `load()`
// gives `ready`. `e2` reaches `p2` only through the re-export in `r1.js`, which tree shaking
// removes. So the chunk of `p2` must not host the runtime: `e2` would import it first for
// `__exportAll`, which builds the namespace object of `n2.js`, and `p2` would run before `p0.js`
// sets `ready` and export `unset`. `p2` sets a global, and its package declares
// `"sideEffects": false`, which lets the bundler drop it when it is unused, not run it earlier. A
// fresh process, because `p2` must not have run yet.
const entry = JSON.stringify(new URL('./dist/e2.js', import.meta.url).href);
const script = `const { load } = await import(${entry}); console.log(await load());`;
const output = execFileSync(process.execPath, ['--input-type=module', '-e', script], {
  encoding: 'utf8',
});
assert.equal(output.trim(), 'ready');
