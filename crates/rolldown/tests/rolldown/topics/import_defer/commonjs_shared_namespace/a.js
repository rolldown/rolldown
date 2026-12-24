// Only static accesses here. Other importers also let the namespace escape.
import defer * as ns from './x.cjs';

export const fooA = () => ns.foo;
export const selfA = () => ns.self();
