import * as direct from './dep/direct.js';
import * as nested from './dep/nested.js';

export const unused = { id: direct.value };
export const unusedNested = { outer: { id: nested.value } };
export const foo = 'bar';
