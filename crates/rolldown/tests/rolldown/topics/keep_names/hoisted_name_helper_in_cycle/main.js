import './early.mjs';
import { Capture as outside } from './dep.js';

export function f() {
  const Capture = () => {};
  return [outside(), typeof Capture];
}
