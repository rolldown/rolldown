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

// A new call must invalidate prior values before a write selects its target.
const a = { flag: false };
const b = { flag: false };
const choose = (value) => value;
function set(target) {
  target.flag = true;
}
set(choose(true) ? a : b);
set(choose(false) ? a : b);
export const written = b.flag ? 1 : 0;
