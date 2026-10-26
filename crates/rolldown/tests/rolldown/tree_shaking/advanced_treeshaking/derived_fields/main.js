globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
class A {
  constructor() {
    return {};
  }
}
class B extends A {
  x = 1;
}

export function main() {
  new B('DEAD_ctor');
  return 1;
}
