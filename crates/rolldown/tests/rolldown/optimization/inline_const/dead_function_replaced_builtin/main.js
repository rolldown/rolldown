import './replace-builtins.js';
import { INDEX, ONE, VALUE, ZERO } from './env.js';

function effect() {
  globalThis.effects = (globalThis.effects ?? 0) + 1;
}

// `replace-builtins.js` replaced these builtins. With the built-in behavior, `Math.abs(ZERO)` is
// 0, `isNaN(ONE)` is false, `parseInt(ONE)` is 1, `VALUE.toUpperCase()` is 'VALUE' and
// `'abc'.charAt(INDEX)` is ''. Each condition reads a constant of `env.js` or calls `effect`, so
// only the constant branch pass can decide it.
if (Math.abs(ZERO)) globalThis.ifStatement = VALUE;

if ('abc'.charAt(INDEX)) globalThis.literalMethod = VALUE;

globalThis.conditional = isNaN(ONE) ? VALUE : 'alternate';

Math.abs(void effect()) && (globalThis.logical = VALUE);

globalThis.coalesce = parseInt(ONE) ?? VALUE;

export function stringMethod() {
  return VALUE.toUpperCase() ? 'consequent' : VALUE;
}
