import './early.mjs';
import { Capture as outside } from './dep.js';

export function __name() {
  return 'user';
}

export function f(Capture = () => {}) {
  return [outside(), __name(), typeof Capture, Capture.name];
}

export function g() {
  const Capture = () => {};
  return [outside(), typeof Capture, Capture.name];
}

export function h(Capture = class {}) {
  return [outside(), typeof Capture, Capture.name];
}
