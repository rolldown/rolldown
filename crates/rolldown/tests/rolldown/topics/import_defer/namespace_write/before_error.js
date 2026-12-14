import defer * as ns from './x.js';

let caught;
try {
  ns.value = 0;
} catch (error) {
  caught = error;
}
export const beforeLaterClassIsGlobalTypeError =
  caught !== undefined && caught.constructor === globalThis.TypeError;
