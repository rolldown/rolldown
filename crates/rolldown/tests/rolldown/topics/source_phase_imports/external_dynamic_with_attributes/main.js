import source wasm from 'ext-a' with { type: 'wasm' };

export const withKey = () => import.source('ext-a', { with: { type: 'wasm' } });
// A legacy `assert` key becomes `with`.
export const assertKey = () => import.source('ext-a', { assert: { type: 'wasm' } });
// No import record: the options stay, and `assert` becomes `with`.
export const computed = (specifier) => import.source(specifier, { assert: { type: 'wasm' } });
export { wasm };
