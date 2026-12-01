import { shared, INLINED } from './shared.js';
import { collide } from './collide.js';
const collide2 = 'PLAIN_A';
function collideLocal() {
  return 1;
}
console.log(shared(), INLINED, collide(), collide2, collideLocal(), __DEFINED__);
export const lazy = () => import('./lazy.js');
