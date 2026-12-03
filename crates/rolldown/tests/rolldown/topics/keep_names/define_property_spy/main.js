import { Capture as outside } from './dep.js';

export function read(Capture = () => {}) {
  return [outside(), Capture.name];
}
