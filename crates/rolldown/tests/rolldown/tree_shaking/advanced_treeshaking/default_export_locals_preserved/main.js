globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
import obj from './object.js';
import value, { set } from './let.js';
import run from './run.js';
import './writer.js';

if (obj.flag) log('LIVE_written');
set();
if (!value) log('LIVE_snapshot');
run();

export const done = true;
