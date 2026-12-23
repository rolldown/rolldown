import def from 'ext-cached';
import defer * as lazy from './lazy-holder.js';

export const getDefault = () => def;
export const getLazyNs = () => lazy.getNs();
