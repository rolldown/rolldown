import assert from 'node:assert';
import { foo as a } from './a.js';

export const obj = {
  method() {
    return function foo() {
      return a;
    };
  },
};

assert.strictEqual(obj.method().name, 'foo');
