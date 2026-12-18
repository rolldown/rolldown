import defer * as shared from './cjs_shared.cjs';

export const readShared = () => [
  shared.obj.method(),
  shared.nil?.method(),
  shared.str.toUpperCase(),
];
