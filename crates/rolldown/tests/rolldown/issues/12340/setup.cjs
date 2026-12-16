const config = require('./config.cjs');
config.apiUrl = 'https://api.example.com';
config.debug = true;

const forwarded = require('./barrel.cjs');
forwarded.apiUrl = 'https://forwarded.example.com';

const getArrowTarget = () => require('./arrow_target.cjs');
getArrowTarget().apiUrl = 'https://arrow.example.com';

// Side-effect-only require discards the exports object, so flags.debug remains inlineable.
require('./flags.cjs');
