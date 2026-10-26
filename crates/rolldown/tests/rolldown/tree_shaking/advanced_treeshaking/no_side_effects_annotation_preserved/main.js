globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
// The alias hides the callback from the `try` rule, so the walk of the callback checks it.
const attempt = (name, run) => {
  const call = run;
  try {
    call();
  } catch (error) {
    log(`${name}: ${error.name}`);
  }
};
import { make, Arrow } from './lib.js';

make(log('LIVE_argument'));
log(`LIVE_result: ${make().length}`);
attempt('LIVE_new_arrow', () => {
  new Arrow();
});

export const done = true;
