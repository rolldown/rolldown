class Agent {}
exports.Agent = Agent;
exports.Direct = class {
  get() {
    return 1;
  }
};
var Local = class {
  get() {
    return 2;
  }
};
exports.Local = Local;
exports.table = 'unused table';
exports.LIMIT = 10;
