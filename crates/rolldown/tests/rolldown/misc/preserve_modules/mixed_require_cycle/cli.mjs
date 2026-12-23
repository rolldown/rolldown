import { pathToFileURL } from 'node:url';
import c from './c.cjs';
import observer from './observe-c.cjs';
import './y.mjs';
import { observed, url } from './observer.mjs';

globalThis.cliLoaded = true;
export const result = observer.self().loaded + ' ' + observed;
export const read = c.read;
export const getMeta = () => import.meta;
export const meta = getMeta();
if (url !== new URL('./leaf.js', import.meta.url).href) throw new Error(url);
if (import.meta.url === pathToFileURL(process.argv[1]).href) console.log(result);
