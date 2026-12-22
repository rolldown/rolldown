export let F = () => {},
  A = () => B(),
  B = () => A();

let f = () => {},
  a = () => b(),
  b = () => a();

let iterated = false;
const iterable = {
  [Symbol.iterator]() {
    iterated = true;
    return [][Symbol.iterator]();
  },
};
const [unused] = iterable,
  used = iterated;

export { f, a, b, used };
