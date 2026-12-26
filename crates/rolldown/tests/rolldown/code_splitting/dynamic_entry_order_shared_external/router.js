import { getContext } from './server.js';
var toNamespace = (all) => {
  const target = {};
  for (const key in all) Object.defineProperty(target, key, { value: all[key], enumerable: true });
  return target;
};
export const getRouter = () => `router(${getContext()})`;
export { toNamespace };
