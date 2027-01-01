function fnDecl() {
  function one() {}
  one.h = 1;
  return one.h;
}
function protoWrite() {
  function Ctor() {}
  Ctor.prototype.v = 2;
  return new Ctor().v;
}
function unreadWrite() {
  function two() {}
  two.h = 1;
  return 3;
}
export const results = [fnDecl(), protoWrite(), unreadWrite()];
