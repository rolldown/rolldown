// The preparation skips the failed `r.js`, because it is evaluated
// (`GatherAsynchronousTransitiveDependencies`). Node 26 rejects this import with the error of `r.js`.
import defer * as t from './t.js';

export const readT = () => t.value;
