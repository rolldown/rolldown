function receiver() {
  return this;
}
let fn = () => 42;
fn = receiver;
exports.local = fn;
exports.replaced = () => 42;
exports.replaced = receiver;
