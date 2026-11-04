import './shadow.js';

// Each module throws a `TypeError` when it runs.
const rejects = (promise) =>
  promise.then(
    () => false,
    (error) => error instanceof TypeError,
  );
export const rejected = Promise.all([
  rejects(import('./missing-global.js')),
  rejects(import('./window-property.js')),
  rejects(import('./caller.js')),
  rejects(import('./late-binding.js')),
]);
