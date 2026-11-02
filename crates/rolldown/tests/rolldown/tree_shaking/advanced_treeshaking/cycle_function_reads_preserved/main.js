// Each binding has a setter that no code calls. Without it, the DCE of the scan stage treats
// the `var` as a constant before the analysis runs.
import './log.js';
import './a1.js';
import './a2.js';
import './r3.js';
import './a4.js';
import './a5.js';
import './self6.js';

export const done = true;
