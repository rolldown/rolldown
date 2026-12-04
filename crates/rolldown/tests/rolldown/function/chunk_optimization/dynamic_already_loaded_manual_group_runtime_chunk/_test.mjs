import assert from 'node:assert/strict';
import { readdirSync } from 'node:fs';
import { join } from 'node:path';

const main = await import('./dist/main.js');
const cli = await import('./dist/cli.js');

assert.equal(main.flag, false);
assert.equal((await main.loadFlag()).default, false);
assert.equal((await main.loadLazy()).lazy, 'a');
assert.equal((await main.loadCjs()).b, 'b');
assert.equal((await cli.loadNode()).flag, false);

const files = readdirSync(join(import.meta.dirname, 'dist')).filter((file) => file.endsWith('.js'));
assert(!files.some((file) => file.startsWith('flag')), `flag.js should stay in node.js: ${files}`);
