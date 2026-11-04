// A function expression and a function declaration that no code uses.
const DEAD_Impl = function (value) {
  this.value = value;
};
DEAD_Impl.prototype = { DEAD_impl_key: 1 };

function DEAD_Declared() {}
DEAD_Declared.prototype = { DEAD_declared_key: 1 };

// A prototype whose method reads other code.
function DEAD_helper() {
  return 1;
}
const DEAD_Proto = {
  DEAD_method() {
    return DEAD_helper();
  },
};
const DEAD_Success = function (value) {
  this.value = value;
};
DEAD_Success.prototype = DEAD_Proto;

export const done = true;
