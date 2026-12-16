import defer * as ns from './x.js';

const key = 'value';
const check = (fn) => {
  try {
    fn();
    return 'none';
  } catch (e) {
    return e.constructor === globalThis.TypeError ? 'TypeError' : `other:${e.constructor.name}`;
  }
};
export const beforeError = check(() => (ns.value = 0));
export const beforeProxyError = check(() => ([ns[key]] = [0]));
