import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';

// Groups take the modules of the entries `entry` and `barrel-entry`, so their entry chunks only
// re-export. `first` imports `read.js` before any entry imports `init.js`, so `read.js` has the
// earlier `exec_order`. An empty entry chunk must still load the chunk of its own module first: that
// chunk imports `init.js` before `read.js`.
// A fresh process for each entry, because `init.js` sets a global that `read.js` reads at load time.
for (const name of ['entry', 'barrel-entry']) {
  const entry = JSON.stringify(new URL(`./dist/${name}.js`, import.meta.url).href);
  const script = `const { value } = await import(${entry}); console.log(value);`;
  const output = execFileSync(process.execPath, ['--input-type=module', '-e', script], {
    encoding: 'utf8',
  });
  assert.equal(output.trim(), 'ready', name);
}
