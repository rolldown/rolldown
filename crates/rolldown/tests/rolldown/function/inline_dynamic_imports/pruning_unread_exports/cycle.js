import { prefix } from './main.js';
import * as messages from './messages.js';

export { messages };

export function run() {
  return prefix + 'b' + messages.live();
}
