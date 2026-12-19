import { names, messages, receiver, changed } from './names.js';

globalThis.runs++;
changed.read = function () {
  return this.value;
};
const options = { format: 'short', ignored: 'unused-local' };
export function read() {
  return [names.first, options.format, messages.hello(), receiver.read(), changed.read()];
}
export const visible = { a: 1, b: 2 };
