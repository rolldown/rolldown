export default function foo() {
  return 1;
}

export function reset() {
  foo = function () {
    return 2;
  };
}
