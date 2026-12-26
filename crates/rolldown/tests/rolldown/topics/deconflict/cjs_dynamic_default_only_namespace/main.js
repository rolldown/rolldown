import cjsCaller from './cjs_caller.cjs';

export const Symbol = { toStringTag: 'top-level' };

export function getDynamicShadowed(Symbol) {
  return {
    localSymbol: Symbol,
    ns: import('./hello.js'),
  };
}

export const loadFreezeShim = () => import('./freeze_shim.js');

export { cjsCaller };
