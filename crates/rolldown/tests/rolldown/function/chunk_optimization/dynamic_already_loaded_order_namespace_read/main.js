import { all } from './reader.js';
import './late.js';

export const value = all.a;
export const loadLazy = () => import('./lazy.js');
