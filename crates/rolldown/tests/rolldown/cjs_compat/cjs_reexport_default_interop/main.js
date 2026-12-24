import lib from './reexport.cjs';
import * as libNs from './reexport.cjs';
import multiLib from './reexport2.cjs';
import * as multiLibNs from './reexport2.cjs';
import babelLib from './babel_reexport.cjs';
import * as babelLibNs from './babel_reexport.cjs';
import condLib from './cond_reexport.cjs';
import * as condLibNs from './cond_reexport.cjs';
import cycle from './cycle_a.cjs';

export const libX = lib.x;
export const libNsX = libNs.default.x;
export const multiLibX = multiLib.x;
export const multiLibNsX = multiLibNs.default.x;
export const babelLibX = babelLib.x;
export const babelLibNsX = babelLibNs.default.x;
export const condLibX = condLib.x;
export const condLibNsX = condLibNs.default.x;
export const cycleX = cycle.x;
