import * as NS from './dep/ns.js';
import { used } from './lib.js';

const entryWrap = (a, b) => ({ a, b });
/* @__PURE__ */ entryWrap(NS.f, NS.g);

export { used };
