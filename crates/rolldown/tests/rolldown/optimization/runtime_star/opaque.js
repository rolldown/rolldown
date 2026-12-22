import { sep } from './barrel.js';
import * as ns from './barrel.js';
console.log(Object.keys(ns).includes('other') && ns.other === 123 ? sep : 'missing');
