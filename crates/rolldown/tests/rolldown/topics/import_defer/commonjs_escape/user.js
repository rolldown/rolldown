import { ns } from './barrel.js';

// The re-export through `barrel.js` reads the same proxy as a local escape.
export const readFoo = () => ns.foo;
