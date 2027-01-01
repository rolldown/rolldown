import { direct, indirect, options } from './dep.js';
export const results = [
  direct ? 'direct' : 'no',
  indirect ? 'indirect' : 'no',
  options.enabled ? 'enabled' : 'no',
];
