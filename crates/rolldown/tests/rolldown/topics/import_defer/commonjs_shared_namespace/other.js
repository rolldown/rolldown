// Import both re-exports of the shared proxy through the main chunk.
import { one, two } from './main.js';

export const getOne = () => one;
export const getTwo = () => two;
