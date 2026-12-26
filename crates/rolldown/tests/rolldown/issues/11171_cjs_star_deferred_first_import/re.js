import defer * as deferred from './cjs.cjs';

export * from './cjs.cjs';
export const readLater = () => deferred.foo;
