globalThis.log = [];
const log = (msg) => globalThis.log.push(msg);
globalThis.unknownValue = true;
const unknown = globalThis.unknownValue;
const andOne = unknown && 1;
const orFalse = unknown || false;
const mixed = unknown ? 1 : 0;
const truthy = unknown ? true : 1;

if (andOne) log('LIVE_and_one');
if (orFalse) log('LIVE_or_false');
if (mixed) log('LIVE_mixed');
if (truthy === true) log('LIVE_truthy_value');
if (truthy != null) log('LIVE_not_nullish');

export const done = true;
