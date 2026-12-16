const config = require('./config.cjs');
config.apiUrl = 'https://api.example.com';
config.debug = true;

const forwarded = require('./barrel.cjs');
forwarded.apiUrl = 'https://forwarded.example.com';

// Concise arrow returning a conditional require() still exposes the exports object.
const getArrowTarget = () => globalThis.preload !== false && require('./arrow_target.cjs');
getArrowTarget().apiUrl = 'https://arrow.example.com';

// Discarded require() forms do not expose the exports object, so flags.debug remains inlineable.
require('./flags.cjs');
globalThis.preload !== false && require('./flags.cjs');
globalThis.preload === false ? globalThis.noop?.() : require('./flags.cjs');
const discardedVoid = () => void require('./flags.cjs');
const discardedComma = () => (require('./flags.cjs'), 1);
discardedVoid();
discardedComma();
for (require('./flags.cjs'); false;) {}
