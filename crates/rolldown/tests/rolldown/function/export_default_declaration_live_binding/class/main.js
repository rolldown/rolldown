export default class Foo {
  v() {
    return 1;
  }
}

export function reset() {
  Foo = class {
    v() {
      return 2;
    }
  };
}
