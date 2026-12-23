export const defaults = { enabled: false };

function generate(options) {
  if (options) return options.forceBraces;
  return defaults.enabled ? 'default' : false;
}

function enabled(value) {
  return value ? 1 : 0;
}

export function check() {
  return [
    generate({ forceBraces: true }),
    generate({ forceBraces: false }),
    generate(),
    enabled(globalThis.unknown && false),
    enabled(true),
  ];
}

// A new call to forward changes an existing argument of choose.
const a = { flag: false };
const b = { flag: false };
const choose = (value) => value;
const forward = (value) => choose(value);
function set(target) {
  target.flag = true;
}
set(choose(true) ? a : b);
set(forward(true) ? a : b);
set(forward(false) ? a : b);
export const written = b.flag ? 1 : 0;

// The same call site can write a different object on its next execution.
const choice = { first: true };
const other = { flag: false };
function apply() {
  set(choice.first ? a : other);
}
apply();
choice.first = false;
apply();
export const repeated = other.flag ? 1 : 0;
