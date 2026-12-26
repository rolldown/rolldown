import { fromFunction, fromVar } from './mod.cjs';

if (fromFunction() !== undefined) throw new Error('Unexpected receiver for fromFunction');
if (fromVar() !== undefined) throw new Error('Unexpected receiver for fromVar');
