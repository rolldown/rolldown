import { early } from './b.js';
import { labels } from './labels.js';

export { early };
export function read() {
  return state ? state.value : 'early';
}
export function messages() {
  return labels.hello();
}
export const held = () => (state ? state.value : 'early');
export const methods = {
  read() {
    return state ? state.value : 'early';
  },
};
export const before = require('./check.js').before;
export var state = { value: 'ready' };
