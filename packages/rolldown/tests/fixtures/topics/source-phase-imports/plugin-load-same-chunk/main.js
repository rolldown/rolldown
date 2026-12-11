import source aStatic from './a.wasm';
import source cStatic from './c.wasm';
import source dStatic from './d.wasm';
import source eStatic from './e.wasm';
import source gStatic from './g.wasm';

export const readA = () => aStatic;
export const loadA = () => import.source('./a.wasm');
export const loadB = () => import.source('./b.wasm');
export const readC = () => cStatic;
export const loadC = () => import.source('./c.wasm');
export const readD = () => dStatic;
export const loadDSource = () => import.source('./d.wasm');
export const loadDEval = () => import('./d.wasm?phase=source');
export const readE = () => eStatic;
export const loadE = () => import.source('./e.wasm');
export const loadF = () => import.source('./f.wasm');
export const readG = () => gStatic;
export const loadG = () => import.source('./g.wasm');
