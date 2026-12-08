import defer * as target from './target.js';
import defer * as runner from './runner.js';

globalThis.readTarget = () => target.value;
export const result = [runner.value, globalThis.observed];
