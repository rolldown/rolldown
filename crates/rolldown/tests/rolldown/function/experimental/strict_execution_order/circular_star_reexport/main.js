import assert from 'node:assert';
import { Item, theme } from './ui.js';

assert.deepStrictEqual([Item, theme], ['item', 'dark']);
