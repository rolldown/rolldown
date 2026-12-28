import { chained, shared, unused } from './shared.js';

export let enabled = false;

shared.value = 'writer';
shared.chained = chained;
chained.value = 'chained';
shared.enable = () => {
  enabled = true;
};
unused.value = 'dropped';
