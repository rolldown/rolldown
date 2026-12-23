import def from 'ext-cached';
import sealedDef from 'ext-sealed';
import defer * as lazy from './lazy-holder.js';

export const getDefault = () => def;
export const getSealedDefault = () => sealedDef;
export const getLazyNs = () => lazy.getNs();
export const getLazySealedNs = () => lazy.getSealedNs();
