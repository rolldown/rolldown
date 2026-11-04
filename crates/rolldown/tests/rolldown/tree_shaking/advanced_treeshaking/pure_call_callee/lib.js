import * as dep from './dep.js';

// The analysis does not know the values of `schema` and `factory`.
const schema = globalThis.schema ?? { pipe: (value) => value, Type: class {} };
const factory = globalThis.factory ?? { make: (value) => value, Type: class {} };
const wrap = (options) => (value) => ({ value, options });

// The existing side-effect flags see the read of `dep` in an object literal as an effect, so the
// sweep asks the analysis. The unused export keeps the declarations through the DCE of the scan
// stage.
const DEAD_call = /*#__PURE__*/ schema.pipe(/*#__PURE__*/ wrap({ key: dep.DEAD_call_value }));
const DEAD_new = /*#__PURE__*/ new schema.Type(/*#__PURE__*/ wrap({ key: dep.DEAD_new_value }));
const DEAD_manual_call = factory.make({ key: dep.DEAD_manual_call_value });
const DEAD_manual_new = new factory.Type({ key: dep.DEAD_manual_new_value });
// The annotation wins over a getter of the callee.
const DEAD_holder = {
  get pipe() {
    globalThis.getterRuns = true;
    return (value) => value;
  },
};
const DEAD_getter = /*#__PURE__*/ DEAD_holder.pipe({ key: dep.DEAD_getter_value });
export const DEAD_record = /*#__PURE__*/ wrap([
  DEAD_call,
  DEAD_new,
  DEAD_manual_call,
  DEAD_manual_new,
  DEAD_getter,
]);

// A call of a function whose body is only a pure call has no effects.
function DEAD_build(input) {
  return /*#__PURE__*/ input.pipe(dep.DEAD_build_value);
}
DEAD_build(schema);

export const done = true;
