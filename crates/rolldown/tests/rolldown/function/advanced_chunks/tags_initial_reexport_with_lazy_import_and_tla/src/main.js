import { a } from 'reexport-pkg';
import('./lazy.js');

console.log(a(), (await import('reexport-pkg')).b());
