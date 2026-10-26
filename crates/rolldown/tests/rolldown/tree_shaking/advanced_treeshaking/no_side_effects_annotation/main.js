globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
import { declared } from './declared.js';
import { listed } from './listed.js';
import { t as aliased } from './aliased.js';
import { Ctor } from './ctor.js';

const a = declared();
const [b] = declared();
const c = listed();
const [d] = listed();
const e = aliased();
const [f, ...g] = aliased();
new Ctor();
const h = new Ctor();

export const done = true;
