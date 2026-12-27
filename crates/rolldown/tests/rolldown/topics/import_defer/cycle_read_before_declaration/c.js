import './d.js';
import defer * as a from './a.js';

export function getDeferred() {
  return a;
}

export function getRequired() {
  return require('./b.js');
}
