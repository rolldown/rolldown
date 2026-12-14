import defer * as ns from './x.js';

export let beforeError = 'none';
try {
  ns.value = 0;
} catch (e) {
  beforeError =
    e.constructor === globalThis.TypeError ? 'TypeError' : `other:${e.constructor.name}`;
}
