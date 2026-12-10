import assert from 'node:assert';
import DefaultDecl from './default-decl.js';
import DefaultExpr from './default-expr.js';

// 'name' at runtime, but Rolldown does not know it. Rolldown always renames `Object` and
// `Promise`, and gives back the name "default", so each class gets a `__name` call.
const key = ['na', 'me'].join('');

// The call follows the declaration.
class Object {
  static [key]() {
    return 1;
  }
}
// The call wraps the class.
var Promise = class {
  static [key]() {
    return 2;
  }
};
assert.deepStrictEqual(
  [Object.name(), Promise.name(), DefaultDecl.name(), DefaultExpr.name()],
  [1, 2, 3, 4],
);
