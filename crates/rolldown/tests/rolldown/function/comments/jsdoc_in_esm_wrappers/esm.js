/** jsdoc of a const */
export const a = () => 'a';

/** jsdoc of a let */
export let b = () => 'b';

/** jsdoc of a destructuring declaration */
export const { c, d } = { c: 'c', d: 'd' };

/** jsdoc of a class */
export class K {}

/** jsdoc of an unused declaration, whose call is not @__PURE__ */
export const unused = (globalThis.effects ??= []).push('unused');

/** jsdoc of a default export */
export default { f: 'f' };
