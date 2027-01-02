// Another chunk imports both bindings of the same deferred namespace.
import defer * as one from './x.cjs';
import defer * as two from './x.cjs';

export const getC1 = () => one;
export const getC2 = () => two;
export { one, two };
