import './early.mjs';
import { Capture as outside } from './dep.js';

export function f(Capture = () => {}) {
  return [outside(), typeof Capture, Capture.name];
}
