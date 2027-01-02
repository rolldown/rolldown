// The loader searches `barrel.js` for `name` too, but `name.js` exports it.
import { name } from './sibling-barrel.js';
console.log(name);
