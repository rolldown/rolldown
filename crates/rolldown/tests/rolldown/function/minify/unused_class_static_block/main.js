import assert from 'node:assert';

let ran = false;
class Unused {
  static {
    ran = true;
  }
}
assert.ok(ran);
