import { pureCall } from './pure.js';

export const events = [];
function record(value) {
  events.push(value);
  return value;
}

export const unusedFirst = pureCall(),
  first = record(1),
  unusedMiddle = () => import('./dead.js'),
  { missing = record(2) } = {},
  unusedEffect = record(3),
  last = () => first + record(4),
  unusedLast = pureCall();

const a = () => b(),
  b = () => a(),
  First = class {
    next = Second;
  },
  Second = class {
    next = First;
  },
  [value] = [last],
  read = () => value();

export { a, b, First, Second, read };
