import assert from 'node:assert/strict';
import fs from 'node:fs';

globalThis.__issue11692CjsResult = undefined;
await import('./dist/main.js');

assert.equal(globalThis.__issue11692CjsResult, 'cjs:42');

const code = fs.readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
assert.ok(!code.includes('__esmMin'), `unexpected __esmMin helper in output:\n${code}`);
assert.ok(!code.includes('init_heavy'), `heavy.js should be unwrapped:\n${code}`);
assert.ok(code.includes('__commonJSMin'), `expected __commonJSMin helper to stay:\n${code}`);
