// The call runs before `lateGlobal` has its value.
function readLate() {
  return lateGlobal.key;
}
readLate();
var lateGlobal = globalThis;
