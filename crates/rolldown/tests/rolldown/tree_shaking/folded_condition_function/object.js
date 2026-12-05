import { identity } from './identity.js';

export const unused = {
  label: identity('unused'),
  fn: true ? () => {} : undefined,
};
