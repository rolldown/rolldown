import * as ns from './ns.js';
import 'ext1';
import 'ext2';
globalThis.order.push(`ns:${Object.keys(ns).includes('e0')}`);
