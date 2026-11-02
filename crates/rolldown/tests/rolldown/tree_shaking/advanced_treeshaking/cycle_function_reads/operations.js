import { hydrate_node, hydrating, set_hydrate_node } from './hydration.js';

export function get_next_sibling(node) {
  return node.nextSibling;
}
// No top-level statement of the cycle calls `child`, so it runs after the cycle finished.
export function child(node) {
  if (!hydrating) return node.firstChild;
  console.log('DEAD_child');
  return set_hydrate_node(hydrate_node.firstChild);
}
