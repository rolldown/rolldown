import { a } from 'reexport-pkg';

console.log(a(), (await import('reexport-pkg')).b());
