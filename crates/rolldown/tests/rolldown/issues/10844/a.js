import { label, lazy } from './b.js';
import { messages } from './messages.js';

export function read() {
  return label(messages.hello());
}

export function load() {
  return lazy();
}
