import { Capture as outside } from './dep.js';

export { result } from './early.mjs';

export function f(Capture = () => {}) {
  return [outside(), Capture.name];
}
