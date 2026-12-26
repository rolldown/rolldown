export { value } from './lib.js';

console.log('unexpected');
export const dropped = console['log']('unexpected');
export const bound = console.log.bind(console);

export function local(console) {
  return console.log(7);
}
