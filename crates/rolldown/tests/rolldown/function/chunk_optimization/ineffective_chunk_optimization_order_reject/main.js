import { service } from './barrel.js';
import 'side-effect';
import { slug } from './slug.js';
globalThis.orderLog.push(service, slug);
export const loadBarrel = () => import('./barrel.js').then((m) => m.service);
