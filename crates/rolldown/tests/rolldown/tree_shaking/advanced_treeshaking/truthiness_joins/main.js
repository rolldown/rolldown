globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
const unknown = globalThis.unknownValue;
const andFalse = unknown && false;
const andZero = unknown && 0;
const orTrue = unknown || true;
const andNull = unknown && null;
const falsyAlternatives = unknown ? false : 0;
const truthyAlternatives = unknown ? true : 1;
function andFalseReturn(x) {
  return x && false;
}
function effect() {
  log('LIVE_effect');
  return unknown && false;
}
function effectConditional() {
  log('LIVE_effect_conditional');
  return unknown ? false : 0;
}

export function main() {
  if (andFalse) log('DEAD_and_false');
  if (andZero) log('DEAD_and_zero');
  if (!orTrue) log('DEAD_or_true');
  if (andNull) log('DEAD_and_null');
  if (falsyAlternatives) log('DEAD_falsy_alternatives');
  if (!truthyAlternatives) log('DEAD_truthy_alternatives');
  if (andFalseReturn(unknown)) log('DEAD_return');
  if (effect()) log('DEAD_effect');
  if (effectConditional()) log('DEAD_effect_conditional');
  return 1;
}
