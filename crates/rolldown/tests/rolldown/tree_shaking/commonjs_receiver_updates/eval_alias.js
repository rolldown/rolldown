import assert from 'node:assert/strict';
import evalLib from './eval_alias.cjs';

function update() {
  const alias = evalLib;
  assert.equal(typeof alias.hook, 'function');
  assert.equal(alias.n, 1);
  eval('alias.n = 2');
}
update();
evalLib.hook();
assert.equal(evalLib.n, 2);
