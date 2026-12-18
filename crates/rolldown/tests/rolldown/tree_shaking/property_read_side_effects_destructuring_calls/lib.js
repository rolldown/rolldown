import { log } from './log.js';

const { a = log('default') } = {};
const { [log('key')]: b } = {};
const { x: { c = log('nested') } = {} } = {};
export const { d = log('export') } = {};

const { removed = 1, [`key`]: removedKey } = {};
