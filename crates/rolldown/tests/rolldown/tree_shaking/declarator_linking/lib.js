import { SECOND, DEBUG } from './constants.js';

function debug() {
  throw new Error('unreachable');
}

export const unused = 60 * SECOND,
  read = () => (DEBUG ? debug() : 1),
  unusedToo = 2 * SECOND;
export const following = 3 * SECOND;
