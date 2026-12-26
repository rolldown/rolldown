import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const code = readFileSync(new URL('./dist/main.js', import.meta.url), 'utf8');
const ctx = { Ext: { foo: 'foo' } };
ctx.globalThis = ctx;
runInNewContext(code, ctx);
assert.equal(ctx.Lib.default(), 'app');
assert.equal(ctx.Lib.foo, 'foo');
// Added after `__toESM` wraps the external, so the keys must come from the raw external.
assert.equal(ctx.Lib.late, 'late');
