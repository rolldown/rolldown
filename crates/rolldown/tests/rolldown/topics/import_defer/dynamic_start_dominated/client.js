// `client` is evaluated before `protocol.js` can call `import()`, so the call starts no
// evaluation that a read of `client` can see. `types.js` needs no record.
import { load } from './protocol.js';
import { serde } from './streams.js';
import { kind } from './types.js';

export const send = async () => [kind, serde, (await load()).serde];
