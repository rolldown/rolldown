import defer * as target from './target.js';

globalThis.events = [];
globalThis.readTarget = () => target.value;
let first;
try {
  first = target.value;
} catch (error) {
  first = error.message;
}
export { first };
