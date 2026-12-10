import './style.js';
export const DEP_VALUE = 'dep-long-string-value';
const state = (globalThis.depState ??= {});
state.ready = true;
