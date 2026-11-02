// `hydration.js` and `operations.js` import each other, like in svelte.
import { get_next_sibling } from './operations.js';

export let hydrating = false;
export let hydrate_node;
export function set_hydrating(value) {
  hydrating = value;
}
export function set_hydrate_node(node) {
  return (hydrate_node = node);
}
export function hydrate_next() {
  return set_hydrate_node(get_next_sibling(hydrate_node));
}

// The own module calls this function only after the declaration of `hydrating`.
function count_reads() {
  return hydrating ? 'DEAD_count' : 0;
}
export const reads = count_reads();
