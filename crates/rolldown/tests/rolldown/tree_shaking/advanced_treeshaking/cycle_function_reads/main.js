import { hydrate_next, hydrating, reads, set_hydrating } from './hydration.js';
import { child } from './operations.js';
import { enabled_handler, mode_label, register } from './runtime.js';

function if_block(node) {
  if (hydrating) {
    hydrate_next();
    set_hydrating(false);
    console.log('DEAD_if_block');
  }
  return child(node);
}

export const first = if_block({ firstChild: 'first' });
export { enabled_handler, mode_label, reads, register };
