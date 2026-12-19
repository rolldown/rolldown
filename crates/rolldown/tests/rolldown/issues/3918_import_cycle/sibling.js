import { load } from './main.js';

// The function is available before main's top-level variables are initialized.
export const ns = await load();
