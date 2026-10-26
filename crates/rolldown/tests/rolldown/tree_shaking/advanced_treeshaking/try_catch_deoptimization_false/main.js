globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
function call(cb) {
  try {
    cb();
  } catch {}
}

export function main() {
  try {
    ({ value: 'DEAD_read' }).value;
  } catch {}
  try {
    ['DEAD_builtin'].map((x) => x);
  } catch {}
  call(() => 'DEAD_callback');
  return 1;
}
