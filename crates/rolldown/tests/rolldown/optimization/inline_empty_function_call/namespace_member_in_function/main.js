import * as ns from './empty.js';

export function load() {
  ns.onMount(() => import('./lazy.js'));
}

export class Holder {
  static init = ns.onMount(() => import('./lazy2.js'));
}
