import 'ext1';
import { snapshot } from './snapshot.js';
import * as ns from './ns.js';

globalThis.order.push(`snapshot:${snapshot}`);
globalThis.order.push(`ns:${Object.keys(ns).includes('e0')}`);
if (snapshot !== 0) {
  throw new Error('snapshot must precede ext0');
}
