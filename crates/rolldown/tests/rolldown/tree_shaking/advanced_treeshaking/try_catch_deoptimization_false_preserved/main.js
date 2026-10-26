globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
function call(cb) {
  try {
    cb();
  } catch {}
}

try {
  null.x;
} catch (error) {
  log(`LIVE_null: ${error.name}`);
}
try {
  log('LIVE_effect');
} catch {}
call(() => log('LIVE_callback'));

export const done = true;
