import * as keysNs from './keys.js';
import * as inNs from './in.js';
import * as spreadNs from './spread.js';
import * as forInNs from './for_in.js';
import * as callNs from './call.js';
import * as assignNs from './assign.js';
import * as returnNs from './return.js';
import * as exportedNs from './exported.js';
import * as dynamicNs from './dynamic.js';
import './rest.js';
import { evalRead } from './eval_reader.js';

const keysAlias = keysNs;
export const keys = Object.keys(keysAlias);

const inAlias = inNs;
export function has(key) {
  return key in inAlias;
}

const spreadAlias = spreadNs;
export const spread = { ...spreadAlias };

const forInAlias = forInNs;
export const forInKeys = [];
for (const name in forInAlias) forInKeys.push(name);

const callAlias = callNs;
export const json = JSON.stringify(callAlias);

const assignAlias = assignNs;
let assigned;
({ LIVE_assign: assigned } = assignAlias);
export { assigned };

const returnAlias = returnNs;
export function getHolder() {
  return { value: returnAlias };
}

export * as exported from './exported.js';
const exportedAlias = exportedNs;
export const exportedA = exportedAlias.a;

const dynamicAlias = dynamicNs;
export const dynamicA = dynamicAlias.a;
export const dynamicKeys = import('./dynamic.js').then((namespace) => Object.keys(namespace));

export const viaEval = evalRead();
export const restError = globalThis.restError;
