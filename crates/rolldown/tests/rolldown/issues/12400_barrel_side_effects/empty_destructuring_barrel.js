export const {} = (() => {
  globalThis.__log ??= [];
  globalThis.__log.push('empty-destructuring-barrel');
  return {};
})();
export { x } from './se1.js';
