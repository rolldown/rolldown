import { shared } from './shared.js';
import defer * as d from './deferred.js';

export const read = () => [shared, ...d.value];
