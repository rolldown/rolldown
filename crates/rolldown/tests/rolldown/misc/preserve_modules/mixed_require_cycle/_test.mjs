import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
// Load the second entry first. Its first import reaches the ESM side of the cycle.
import { seen, readY } from './dist/main.js';
assert.equal(seen, 'xy');
assert.equal(readY(), seen);

// Both dependencies must run before the observer, including the separate x/y cycle.
const cli = fileURLToPath(new URL('./dist/cli.js', import.meta.url));
assert.equal(execFileSync(process.execPath, [cli], { encoding: 'utf8' }).trim(), 'c xy');

// Loading the other side first must leave the CLI lazy and callable.
const { default: c } = await import('./dist/c.js');
assert.equal(globalThis.cliLoaded, undefined);
const { result, meta } = c.read();
assert.equal(result, 'c xy');
// require() initialized the module without loading its facade.
assert.equal(meta.filename, cli);
assert.equal(meta, (await import('./dist/cli.js')).getMeta());
