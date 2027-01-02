// The wrapper returns the proxy declared alongside the CommonJS factory.
import defer * as ns from './cjs.js';

export const get = () => ns;
