exports.a = 'basic-a';
exports.b = 'basic-unused';
const tag = Symbol.for('tag');
exports.tag = tag;
exports.read = function () {
  return 42;
};
exports.Component = Component;
function Component(props) {
  this.props = props;
  this.refs = {};
}
exports.dead = dead;
dead.prototype.method = () => 42;
function dead() {
  return this.b;
}
