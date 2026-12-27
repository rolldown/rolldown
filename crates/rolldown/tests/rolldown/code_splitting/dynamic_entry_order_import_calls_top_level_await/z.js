import './slow.js';
import './a.js';

(globalThis.log ??= []).push('z');
