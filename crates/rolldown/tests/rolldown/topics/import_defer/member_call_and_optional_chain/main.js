import log from './log.cjs';
import defer * as esm from './esm.js';
import defer * as missing from './missing.js';
import defer * as barrel from './barrel.js';
import defer * as cjs from './cjs.cjs';
import defer * as cjsShared from './cjs_shared.cjs';
import { readShared } from './shared.js';

export const logSteps = [[...log]];
let keyCalls = 0;
const trackKey = () => ((keyCalls += 1), 'k');

// First access on `esm` is an ordinary object member call.
const firstEsmCall = esm.obj.method('a');
logSteps.push([...log]);
export const esmResults = [
  firstEsmCall,
  esm.obj['kebab-method']('b'),
  esm.obj.nested.inner(),
  esm.obj.nested.tag`hi ${1}`,
  esm.obj?.method('c'),
  esm.obj?.nested?.inner(),
  esm.obj?.method?.('d'),
  esm.obj.method?.('e'),
  esm?.obj.method('f'),
  esm?.obj?.method('g'),
  esm.maybe?.method(),
  esm.maybe?.a.b(),
  esm.maybe?.method().prop,
  esm.maybe?.a[trackKey()](),
  new esm.obj.Ctor(9).v,
  esm.nil?.method(),
  esm.undef?.method(),
  esm.str.toUpperCase(),
  esm.str?.toUpperCase(),
  esm.num.toFixed(1),
  esm.directRead(),
  esm.directRead?.(),
  esm.directTag`tag ${1}`,
];

// First access on `missing` is a folded `void 0` optional call.
const firstMissingOpt = missing.missing?.method();
logSteps.push([...log]);
let missingCallThrew = false;
try {
  missing.missing.method();
} catch (e) {
  missingCallThrew = e instanceof TypeError;
}
export const missingResults = [
  firstMissingOpt,
  missing.missing?.a.b(),
  missing.missing?.prop,
  missingCallThrew,
];

export const barrelResults = [
  barrel.read(),
  barrel.read?.(),
  barrel.tag`bar ${3}`,
  barrel.obj.method('r'),
  barrel.obj?.method('r2'),
  barrel.maybe?.method(),
];
logSteps.push([...log]);

// First access on `cjs` is an ordinary object member call.
const firstCjsCall = cjs.obj.method('x');
logSteps.push([...log]);
export const cjsResults = [
  firstCjsCall,
  cjs.obj['kebab-method']('y'),
  cjs.obj.nested.tag`cjs ${2}`,
  cjs.obj?.method('z'),
  cjs.maybe?.method(),
  cjs.maybe?.a[trackKey()](),
  cjs.nil?.method(),
  cjs.nil?.a.b(),
  cjs.undef?.method(),
  cjs.str.toUpperCase(),
  cjs.str?.toUpperCase(),
  cjs.num.toFixed(1),
  cjs.default.nil?.method(),
  cjs.default.str.toUpperCase(),
];

// First access on `cjsShared` is an inlined `null` optional call.
const firstSharedOpt = cjsShared.nil?.method();
logSteps.push([...log]);
export const sharedResults = [
  firstSharedOpt,
  cjsShared.str.toUpperCase(),
  cjsShared.obj?.method(),
  readShared(),
];
export const dynamicKeyCalls = keyCalls;
