import * as ns from './pure/owner-proxy.js';
import './read.js';
import { E } from './barrel.js';

export const run = () => [ns.E, E];
