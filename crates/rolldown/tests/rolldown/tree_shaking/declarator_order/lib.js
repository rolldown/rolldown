import { noop } from './noop.js';

export var before = after,
  after = 42;
if (before !== undefined || after !== 42) throw new Error('unexpected var initialization');

export const ready = () => 1,
  unused = noop(ready),
  early = noop(later),
  later = () => 2;
