import defer * as ns from './x.js';

const key = 'value';
export const beforeError = [() => (ns.value = 0), () => ([ns[key]] = [0])].map((fn) => {
  try {
    fn();
    return 'none';
  } catch (e) {
    return e.constructor === globalThis.TypeError ? 'TypeError' : `other:${e.constructor.name}`;
  }
});
