import { pathToFileURL } from 'node:url';
import c from './c.cjs';
import sawC from './observe-c.cjs';
import './y.mjs';
import { observed } from './observer.mjs';

globalThis.cliLoaded = true;
export const result = sawC + ' ' + observed;
export const read = c.read;
if (import.meta.url === pathToFileURL(process.argv[1]).href) console.log(result);
