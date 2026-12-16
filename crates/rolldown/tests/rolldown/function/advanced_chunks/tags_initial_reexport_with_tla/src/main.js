import { a } from 'pkg';

console.log(a(), (await import('pkg')).a());
