import assert from 'node:assert/strict';
import fs from 'node:fs';

globalThis.__issue11692Result = undefined;
await import('./dist/main.js');

assert.equal(globalThis.__issue11692Result, '[a]');

const code = fs.readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.ok(!code.includes('__esmMin'), `unexpected __esmMin wrapper in output:\n${code}`);
assert.ok(!code.includes('init_'), `unexpected init_* wrapper in output:\n${code}`);
