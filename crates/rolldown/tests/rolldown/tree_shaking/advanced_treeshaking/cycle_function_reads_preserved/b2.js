import { log } from './log.js';
import { mode2 } from './a2.js';

const read2 = () => (mode2 === 'on' ? 'NEVER_on' : 'LIVE_holder_early');
log(read2());
